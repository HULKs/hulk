use std::{
    future::Future,
    num::NonZeroUsize,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use booster::ImuState;
use camera_lookup::interpolate_robot_camera;
use color_eyre::{Result, eyre::eyre};
use coordinate_systems::{Head, LeftCameraPixel, Robot};
use field_mark_association::{AssociationMap, FieldMarkAssociationParameters};
use kinematics::robot_kinematics::RobotKinematics;
use processor::Processor;
use projection::CameraMatrix;
use ros_z::{
    cache::Cache,
    context::Context,
    node::Node,
    parameter::NodeParametersExt,
    qos::{QosDurability, QosHistory, QosProfile},
    time::Time,
};
use ros_z_streams::{CreateFutureMapBuilder, FutureMap, FutureQueueSubscriber, FutureResult};
use tokio::{sync::mpsc, task::JoinSet};
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, LocalizationStatus},
    object_detection::{Object, RobocupObjectLabel},
    odometry::KinematicOdometryDelta,
    primary_state::PrimaryState,
    time_wrapper::TimeWrapper,
    visual_localization::{GlobalLocalizationDebug, VisualLocalizationFrame},
    visual_odometry::VisualOdometer,
};

use crate::{EkfDiagnostics, Localization3dParameters, ekf::State};

mod processor;

type Detections = Vec<Object<RobocupObjectLabel>>;
type Inputs = FutureMap<(
    FutureQueueSubscriber<ImuState>,
    FutureQueueSubscriber<Detections>,
    FutureQueueSubscriber<KinematicOdometryDelta>,
    FutureQueueSubscriber<VisualOdometer>,
    FutureQueueSubscriber<TimeWrapper<RobotKinematics>>,
)>;
type Batch = FutureResult<Measurements>;
type Measurements = (
    Option<ImuState>,
    Option<Detections>,
    Option<KinematicOdometryDelta>,
    Option<VisualOdometer>,
    Option<TimeWrapper<RobotKinematics>>,
);

fn robot_camera_at(
    head: &Cache<CameraMatrix<Head, LeftCameraPixel>>,
    kinematics: &Cache<TimeWrapper<RobotKinematics>>,
    time: Time,
    max_gap: Duration,
) -> Option<CameraMatrix<Robot, LeftCameraPixel>> {
    let camera = *head.get_before(time)?;
    let before = kinematics.get_before(time)?;
    let after = kinematics.get_after(time)?;
    interpolate_robot_camera(camera, [&before, &after], time, max_gap)
}

async fn inputs(node: &Node, lag: Duration) -> Result<Inputs> {
    Ok(node
        .create_future_map_builder()
        .create_future_subscriber("inputs/imu_state", lag)
        .await?
        .create_future_subscriber("detected_objects", lag)
        .await?
        .create_future_subscriber("odometry/kinematic_delta", lag)
        .await?
        .create_future_subscriber(
            "visual_odometry/current_left_camera_to_visual_odometer",
            lag,
        )
        .await?
        .create_future_subscriber("robot_kinematics", lag)
        .await?
        .build())
}

pub fn run_boxed(ctx: Arc<Context>) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
    Box::pin(run(ctx))
}

// Keep reading announcements while the worker runs global matching.
async fn collect(
    node: Arc<Node>,
    mut source: Inputs,
    lag: Duration,
    timeout: Duration,
    sender: mpsc::Sender<Batch>,
) -> Result<()> {
    let mut deadline = node.clock().now().saturating_add(timeout);
    loop {
        tokio::select! {
            biased;
            _ = node.clock().sleep_until(deadline) => {
                // A publisher may disappear after announcing a sample. Drop the whole ordering
                // window and let the consumer handle the IMU gap.
                tracing::warn!("localization input watermark stalled; reconnecting");
                source = inputs(&node,lag).await?;
                deadline = node.clock().now().saturating_add(timeout);
            }
            item = source.recv() => {
                let batch = item?.persistent;
                if !batch.is_empty() {
                    sender.send(batch).await?;
                    deadline = node.clock().now().saturating_add(timeout);
                }
            }
        }
    }
}

pub async fn run(ctx: Arc<Context>) -> Result<()> {
    let node = Arc::new(ctx.create_node("localization3d").build().await?);
    let settings = node.bind_parameter_as::<Localization3dParameters>("localization3d")?;
    let mut changes = settings.subscribe();
    let baseline = settings.snapshot();
    settings.add_validation_hook(move |candidate| baseline.typed().validate_update(candidate))?;
    let startup = settings.snapshot();
    let startup = startup.typed();
    // Match the final detections against the EKF state at exposure time.
    let mut map = AssociationMap::default();
    let association = ctx.create_node("field_mark_association").build().await?;
    let association_settings = association
        .bind_parameter_as::<FieldMarkAssociationParameters>("field_mark_association")?;
    association_settings.add_validation_hook(FieldMarkAssociationParameters::validate)?;
    let visual = association
        .publisher::<TimeWrapper<VisualLocalizationFrame>>(
            "field_mark_association/visual_localization",
        )
        .build()
        .await?;
    let debug = association
        .publisher::<Option<GlobalLocalizationDebug>>("debug/global_localization")
        .build()
        .await?;
    let latched = QosProfile {
        durability: QosDurability::TransientLocal,
        history: QosHistory::KeepLast(NonZeroUsize::MIN),
        ..Default::default()
    };
    let head = node
        .subscriber::<CameraMatrix<Head, LeftCameraPixel>>("head_to_left_camera_pixel")
        .qos(latched)
        .cache(startup.inputs.camera_cache)
        .build()
        .await?;
    // Interpolation needs the kinematics sample after the exposure.
    let kinematics = node
        .subscriber::<TimeWrapper<RobotKinematics>>("robot_kinematics")
        .cache(startup.inputs.camera_cache)
        .with_stamp(|v| v.time)
        .build()
        .await?;
    let field = node
        .subscriber::<FieldDimensions>("field_dimensions")
        .qos(latched)
        .cache(startup.inputs.field_cache)
        .build()
        .await?;
    let primary = node
        .subscriber::<PrimaryState>("primary_state")
        .qos(latched)
        .build()
        .await?;
    let estimates = node
        .publisher::<LocalizationEstimate>("localization/estimate")
        .build()
        .await?;
    let diagnostics = node
        .publisher::<EkfDiagnostics>("debug/ekf_diagnostics")
        .build()
        .await?;
    let statuses = node
        .publisher::<LocalizationStatus>("localization/status")
        .qos(latched)
        .build()
        .await?;
    let source = inputs(&node, startup.timing.announcement_lag).await?;
    let (sender, mut batches) = mpsc::channel(startup.inputs.imu_queue);
    let mut collector = JoinSet::new();
    collector.spawn(collect(
        node.clone(),
        source,
        startup.timing.announcement_lag,
        startup.tracking_timeout,
        sender,
    ));
    let mut processor = Processor::new(node.clock().now());
    let mut published = processor.tracker.status;
    statuses.publish(node.clock().now(), &published).await?;
    let mut damping = true;
    let mut last_diagnostic = None;
    tracing::info!("localization3d running ordered invariant EKF");
    loop {
        let deadline = processor.tracker.deadline(settings.snapshot().typed());
        let batch = tokio::select! {
            biased;
            state = primary.recv() => {
                let next = state? == PrimaryState::Damping;
                if damping && !next {
                    processor.start_epoch(node.clock().now());
                }
                damping = next;
                None
            }
            changed = changes.changed() => {
                changed?;
                None
            }
            _ = async {
                match deadline {
                    Some(time) => node.clock().sleep_until(time).await,
                    None => std::future::pending().await,
                }
            } => None,
            result = collector.join_next() => return result.ok_or_else(||eyre!("missing input collector"))??,
            item = batches.recv() => Some(item.ok_or_else(||eyre!("input collector stopped"))?),
        };
        let started = Instant::now();
        let config = settings.snapshot();
        let p = config.typed();
        for (time, measurements) in batch.into_iter().flatten() {
            let now = node.clock().now();
            let output = processor.process(
                time,
                now,
                measurements,
                p,
                || robot_camera_at(&head, &kinematics, time, p.timing.max_camera_gap),
                |tracker, objects, camera| {
                    let field = field.get_latest()?;
                    let snapshot = association_settings.snapshot();
                    let parameters = snapshot.typed();
                    if now.abs_diff(time) > parameters.max_detection_age {
                        return None;
                    }
                    Some(tokio::task::block_in_place(|| {
                        processor::associate(tracker, &mut map, objects, camera, &field, parameters)
                    }))
                },
            );
            if let Some(output) = output {
                if let Some(frame) = output.frame {
                    visual.publish(association.clock().now(), &frame).await?;
                }
                debug
                    .publish(association.clock().now(), &output.debug)
                    .await?;
            }
        }
        let estimate = processor.finish_batch(node.clock().now(), p);
        let tracker = &processor.tracker;
        if published != tracker.status {
            statuses
                .publish(node.clock().now(), &tracker.status)
                .await?;
            published = tracker.status;
        }
        if let Some((estimate, measurement_count)) = estimate {
            estimates.publish(estimate.time, &estimate).await?;
            if last_diagnostic
                .is_none_or(|last: Time| estimate.time.abs_diff(last) >= p.diagnostic_interval)
                && let Some(motion) = &tracker.motion
            {
                last_diagnostic = Some(estimate.time);
                let duration = started.elapsed();
                diagnostics
                    .publish_if_subscribed(node.clock().now(), || {
                        std::future::ready(EkfDiagnostics {
                            time: estimate.time,
                            epoch: estimate.epoch,
                            duration,
                            state_count: State::DIMENSION,
                            measurement_count,
                            imu_bias: motion.filter.bias(),
                        })
                    })
                    .await?;
            }
        }
    }
}
