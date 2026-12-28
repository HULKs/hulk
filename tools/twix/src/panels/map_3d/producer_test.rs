use std::time::Duration;

use bevy::prelude::{Vec3, World};
use color_eyre::{Result, eyre::WrapErr};
use kinematics::robot_kinematics::RobotKinematics;
use linear_algebra::{Isometry2, Isometry3, point, vector};
use projection::Pinhole;
use ros_z::{
    Message,
    qos::{QosDurability, QosProfile},
};
use tokio::{runtime::Handle, time::timeout};
use types::{
    nv12_image::Nv12Image,
    time_wrapper::TimeWrapper,
    visual_localization::{FieldMarkAssociation, VisualLocalizationFrame},
};

use super::{BallState, FieldDimensions, Observations, Settings, ViewerData, sync_observations};
use crate::{
    backend::RobotBackend,
    panel::PanelCreationContext,
    panels::{
        camera::HeadCamera,
        image::decode_image,
        tests::{tracking_estimate, tracking_status},
    },
};

const TIMEOUT: Duration = Duration::from_secs(5);

async fn wait_for<T>(
    scene: &mut Observations,
    context: &PanelCreationContext<'_>,
    select: impl Fn(ViewerData) -> Option<T>,
) -> Result<T> {
    timeout(TIMEOUT, async {
        loop {
            if let Some(value) = scene.update(context)?.and_then(&select) {
                return Ok(value);
            }
            tokio::task::yield_now().await;
        }
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_scene_uses_nv12_source_time_and_measured_kinematics() -> Result<()> {
    live_scene(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_association_neither_rewinds_nor_overlays_a_newer_image() -> Result<()> {
    live_scene(true).await
}

async fn live_scene(display_newer_image: bool) -> Result<()> {
    let backend = RobotBackend::isolated_for_test(Handle::current(), "/map_test".into()).await?;
    let node = backend.node();
    let context = PanelCreationContext {
        backend: backend.into(),
        value: None,
        egui_context: Default::default(),
    };
    let settings = Settings {
        associations: true,
        ..Default::default()
    };
    let mut observations = Observations::new(&context, &settings)?;
    assert!(observations.is_bound(&context));

    let image_topic = "/map_test/inputs/left_image";
    let images = node.publisher::<Nv12Image>(image_topic).build().await?;
    let mut catalog = context.backend.topics().subscribe_updates();
    timeout(
        TIMEOUT,
        catalog.wait_for(|snapshot| {
            snapshot.topics.iter().any(|topic| {
                topic.name == image_topic && topic.type_info.name == Nv12Image::type_name()
            })
        }),
    )
    .await??;
    assert!(!observations.is_bound(&context));
    observations = Observations::new(&context, &settings)?;
    assert!(observations.is_bound(&context));
    let mut without_camera = Observations::new(
        &context,
        &Settings {
            camera: false,
            ..settings
        },
    )?;

    let latched = QosProfile {
        durability: QosDurability::TransientLocal,
        ..Default::default()
    };
    let poses = node.publisher("/map_test/robot_kinematics").build().await?;
    let calibration = node
        .publisher("/map_test/head_to_left_camera_pixel")
        .qos(latched)
        .build()
        .await?;
    let statuses = node
        .publisher("/map_test/localization/status")
        .qos(latched)
        .build()
        .await?;
    let estimates = node
        .publisher("/map_test/localization/estimate")
        .build()
        .await?;
    let marks = node
        .publisher("/map_test/field_mark_association/visual_localization")
        .build()
        .await?;

    assert!(marks.wait_for_subscribers(1, TIMEOUT).await);
    assert!(images.wait_for_subscribers(1, TIMEOUT).await);
    assert!(poses.wait_for_subscribers(1, TIMEOUT).await);
    assert!(calibration.wait_for_subscribers(1, TIMEOUT).await);
    assert!(statuses.wait_for_subscribers(1, TIMEOUT).await);
    assert!(estimates.wait_for_subscribers(1, TIMEOUT).await);

    let head_camera = HeadCamera {
        extrinsic: Isometry3::from_translation(vector![0.125, 0.0, 0.0]),
        ..Default::default()
    };
    let mut before = RobotKinematics::default();
    before.head.head_to_robot = Isometry3::from_translation(vector![0.25, 0.0, 0.0]);
    let mut after = RobotKinematics::default();
    after.head.head_to_robot = Isometry3::from_translation(vector![0.5, 0.0, 0.0]);
    let image = Nv12Image {
        width: 2,
        height: 2,
        frame_identifier: 42,
        data: vec![16, 16, 16, 16, 128, 128],
    };
    let time = node.clock().now() - Duration::from_millis(10);
    let before_time = time - Duration::from_millis(1);
    let nanos = time.as_nanos();
    calibration
        .publish(time - Duration::from_millis(50), &head_camera)
        .await?;
    statuses.publish(time, &tracking_status(nanos)).await?;
    estimates
        .publish(time, &tracking_estimate(nanos, 3.0))
        .await?;
    poses.publish(before_time, &before).await?;
    // Let the pose fallback confirm delivery before publishing the other bracket endpoint.
    let pose = wait_for(&mut observations, &context, |data| data.robot_kinematics).await?;
    assert_eq!(pose.source_time, before_time);
    poses
        .publish(time + Duration::from_millis(3), &after)
        .await?;
    images.publish(time, &image).await?;

    let (sample, localization, pose, camera) = wait_for(&mut observations, &context, |data| {
        assert!(data.field_mark_associations.is_empty());
        Some((
            data.camera_frame?,
            data.localization?,
            data.robot_kinematics?,
            data.camera_geometry?,
        ))
    })
    .await?;
    assert_eq!(sample.record.time, time);
    let pixels = decode_image(&sample)?.into_rgba8();
    assert_eq!(pixels.into_raw(), [0, 0, 0, 255].repeat(4));
    assert_eq!(localization.inner.translation.x, 3.0);
    assert_eq!(pose.source_time, before_time);
    assert_eq!(pose.value.head.head_to_robot, before.head.head_to_robot);
    let interpolated_x = 0.25 + 0.25 * (0.5 - 0.25);
    assert_eq!(camera.extrinsic.inner.translation.x, 0.125 - interpolated_x);

    // The delayed match should anchor the scene even with a newer estimate available.
    let newer = time + Duration::from_millis(2);
    estimates
        .publish(newer, &tracking_estimate(newer.as_nanos(), 5.0))
        .await?;
    wait_for(&mut without_camera, &context, |data| {
        data.localization
            .filter(|pose| pose.inner.translation.x == 5.0)
    })
    .await?;

    let status = tracking_status(nanos);
    if display_newer_image {
        images.publish(newer, &image).await?;
        wait_for(&mut observations, &context, |data| {
            assert!(data.field_mark_associations.is_empty());
            (data.camera_frame?.record.time == newer
                && data.localization?.inner.translation.x == 5.0)
                .then_some(())
        })
        .await?;
    }

    let mut association = TimeWrapper {
        time,
        inner: VisualLocalizationFrame {
            epoch: status.epoch,
            generation: status.generation,
            source: Default::default(),
            robot_to_camera: Isometry3::wrap(nalgebra::Isometry3::new(
                nalgebra::vector![0.0, 0.0, 1.0],
                nalgebra::vector![std::f32::consts::PI, 0.0, 0.0],
            )),
            camera_intrinsic: Pinhole::new(nalgebra::vector![2.0, 2.0], point![0.0, 0.0]),
            associations: vec![FieldMarkAssociation {
                detection: point![1.0, 0.0],
                field_point: point![4.0, 0.0, 0.0],
            }],
        },
    };
    marks.publish(node.clock().now(), &association).await?;
    // Confirm A arrived before checking the image scene, without a timing delay.
    let data = wait_for(&mut without_camera, &context, |data| {
        (!data.field_mark_associations.is_empty()).then_some(data)
    })
    .await?;
    assert!(data.camera_frame.is_none());
    assert!(data.camera_geometry.is_none());
    assert_eq!(data.field_mark_associations.len(), 1);
    let (start, end) = data.field_mark_associations[0];
    assert!(start.distance(Vec3::new(3.5, 0.08, 0.0)) < 1e-5);
    assert_eq!(end, Vec3::new(4.0, 0.08, 0.0));

    if display_newer_image {
        if let Some(data) = observations.update(&context)? {
            assert_eq!(
                data.camera_frame.map(|sample| sample.record.time),
                Some(newer)
            );
            assert!(data.field_mark_associations.is_empty());
        }
        association.time = newer;
        association.inner.associations[0].field_point = point![6.0, 0.0, 0.0];
        marks.publish(node.clock().now(), &association).await?;
    }
    let expected = if display_newer_image { newer } else { time };
    let data = wait_for(&mut observations, &context, |data| {
        assert_eq!(
            data.camera_frame.as_ref().map(|sample| sample.record.time),
            Some(expected)
        );
        (!data.field_mark_associations.is_empty()).then_some(data)
    })
    .await?;
    assert!(data.camera_geometry.is_some());
    assert_eq!(data.field_mark_associations.len(), 1);
    let (start, end) = data.field_mark_associations[0];
    let x = if display_newer_image { 5.0 } else { 3.0 };
    assert!(start.distance(Vec3::new(x + 0.5, 0.08, 0.0)) < 1e-5);
    assert_eq!(end, Vec3::new(x + 1.0, 0.08, 0.0));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_scene_recovers_from_failed_optional_kinematics() -> Result<()> {
    let backend = RobotBackend::isolated_for_test(Handle::current(), "/optional".into()).await?;
    let node = backend.node();
    let context = PanelCreationContext {
        backend: backend.into(),
        value: None,
        egui_context: Default::default(),
    };
    let mut scene = Observations::new(
        &context,
        &Settings {
            camera: false,
            ..Default::default()
        },
    )?;
    let empty = wait_for(&mut scene, &context, Some)
        .await
        .wrap_err("waiting for initial empty scene")?;
    assert!(empty.localization.is_none());
    assert!(empty.robot_kinematics.is_none());
    assert!(empty.errors.is_empty());

    let topic = "/optional/robot_kinematics";
    let estimates = node
        .publisher("/optional/localization/estimate")
        .build()
        .await?;
    let statuses = node
        .publisher("/optional/localization/status")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;
    assert!(statuses.wait_for_subscribers(1, TIMEOUT).await);
    assert!(estimates.wait_for_subscribers(1, TIMEOUT).await);
    let time = node.clock().now();
    statuses
        .publish(time, &tracking_status(time.as_nanos()))
        .await?;
    estimates
        .publish(time, &tracking_estimate(time.as_nanos(), 3.0))
        .await?;
    wait_for(&mut scene, &context, |data| data.localization)
        .await
        .wrap_err("waiting for localization before introducing incompatible kinematics")?;
    let incompatible = node.publisher::<u64>(topic).build().await?;
    incompatible.publish(time, &42).await?;
    let failed = wait_for(&mut scene, &context, |data| {
        (data.localization.is_some()
            && data
                .errors
                .iter()
                .any(|error| error.contains("Robot kinematics")))
        .then_some(data)
    })
    .await
    .wrap_err("waiting for localization with incompatible robot kinematics")?;
    assert!(failed.robot_kinematics.is_none());

    drop(incompatible);
    let absent = wait_for(&mut scene, &context, |data| {
        data.errors.is_empty().then_some(data)
    })
    .await
    .wrap_err("waiting for failed input to become absent")?;
    assert!(absent.robot_kinematics.is_none());
    assert_eq!(absent.localization, failed.localization);

    // Keep the single recovery sample available while discovery replaces the u64 feed.
    let poses = node
        .publisher(topic)
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;
    poses.publish(time, &RobotKinematics::default()).await?;
    let recovered = wait_for(&mut scene, &context, |data| {
        data.robot_kinematics.is_some().then_some(data)
    })
    .await
    .wrap_err("waiting for scene to recover after publishing valid robot kinematics")?;
    assert_eq!(recovered.localization, failed.localization);
    assert!(recovered.errors.is_empty(), "{:?}", recovered.errors);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn localization_failure_does_not_freeze_ball_or_field() -> Result<()> {
    let backend = RobotBackend::isolated_for_test(Handle::current(), "/layers".into()).await?;
    let node = backend.node();
    let context = PanelCreationContext {
        backend: backend.into(),
        value: None,
        egui_context: Default::default(),
    };
    let mut settings = Settings {
        camera: false,
        ..Default::default()
    };
    let mut scene = None;
    let mut world = World::new();
    world.insert_resource(settings.clone());
    world.insert_resource(ViewerData::default());
    sync_observations(&mut world, &mut scene, &settings, &context)?;
    let latched = QosProfile {
        durability: QosDurability::TransientLocal,
        ..Default::default()
    };
    let dimensions = node
        .publisher("/layers/field_dimensions")
        .qos(latched)
        .build()
        .await?;
    let estimates = node
        .publisher("/layers/localization/estimate")
        .build()
        .await?;
    let balls = node.publisher("/layers/ball_state").build().await?;
    assert!(dimensions.wait_for_subscribers(1, TIMEOUT).await);
    assert!(estimates.wait_for_subscribers(1, TIMEOUT).await);
    assert!(balls.wait_for_subscribers(1, TIMEOUT).await);

    let time = node.clock().now() - Duration::from_millis(10);
    dimensions.publish(time, &FieldDimensions::SPL_2025).await?;
    // Establish a scene before introducing a failing optional source.
    timeout(TIMEOUT, async {
        while world.resource::<ViewerData>().field_dimensions.is_none() {
            sync_observations(&mut world, &mut scene, &settings, &context)?;
            tokio::task::yield_now().await;
        }
        Ok::<_, color_eyre::Report>(())
    })
    .await
    .wrap_err("waiting for initial field dimensions")??;
    let statuses = node
        .publisher::<u64>("/layers/localization/status")
        .qos(latched)
        .build()
        .await?;
    assert!(statuses.wait_for_subscribers(1, TIMEOUT).await);
    statuses.publish(time, &42).await?;
    for x in [1, 2] {
        let at = time + Duration::from_millis(x);
        let ball = BallState {
            ball_in_field: point![x as f32, 0.0],
            ..BallState::new_at_center(Isometry2::identity())
        };
        balls.publish(at, &Some(ball)).await?;
        estimates
            .publish(at, &tracking_estimate(at.as_nanos(), 3.0))
            .await?;
        timeout(TIMEOUT, async {
            loop {
                sync_observations(&mut world, &mut scene, &settings, &context)?;
                let data = world.resource::<ViewerData>();
                if data.ball == Some(ball)
                    && data.field_dimensions.is_some()
                    && data
                        .errors
                        .iter()
                        .any(|error| error.starts_with("Localization:"))
                {
                    assert!(data.localization.is_none());
                    return Ok::<_, color_eyre::Report>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .wrap_err("waiting for ball and field despite invalid localization")??;
    }

    // Keep the volatile ball sample while releasing the pose feeds.
    settings.robot = false;
    sync_observations(&mut world, &mut scene, &settings, &context)?;
    let mut revisions = node.graph().watch_revisions();
    timeout(TIMEOUT, async {
        while statuses.has_subscribers() || estimates.has_subscribers() {
            assert!(revisions.changed().await.is_some());
        }
    })
    .await
    .wrap_err("field and ball retained pose feeds")?;
    assert!(balls.has_subscribers());
    let data = world.resource::<ViewerData>();
    assert!(data.errors.is_empty());
    assert_eq!(data.ball.map(|ball| ball.ball_in_field.x()), Some(2.0));

    settings.ball = false;
    sync_observations(&mut world, &mut scene, &settings, &context)?;
    timeout(TIMEOUT, async {
        while balls.has_subscribers() {
            assert!(revisions.changed().await.is_some());
        }
    })
    .await
    .wrap_err("field-only scene retained non-field feeds")?;
    assert!(dimensions.has_subscribers());
    assert!(world.resource::<ViewerData>().field_dimensions.is_some());

    settings.field = false;
    sync_observations(&mut world, &mut scene, &settings, &context)?;
    assert!(scene.is_none());
    let data = world.resource::<ViewerData>();
    assert!(data.field_dimensions.is_none() && data.ball.is_none() && data.errors.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ball_advances_after_dimensions_without_estimates() -> Result<()> {
    check_ball_without_estimates(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn robot_layer_does_not_freeze_ball_without_estimates() -> Result<()> {
    check_ball_without_estimates(true).await
}

async fn check_ball_without_estimates(robot: bool) -> Result<()> {
    let backend = RobotBackend::isolated_for_test(Handle::current(), "/ball".into()).await?;
    let node = backend.node();
    let context = PanelCreationContext {
        backend: backend.into(),
        value: None,
        egui_context: Default::default(),
    };
    let mut scene = Observations::new(
        &context,
        &Settings {
            robot,
            camera: false,
            field: false,
            ..Default::default()
        },
    )?;
    let dimensions = node
        .publisher("/ball/field_dimensions")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;
    let balls = node.publisher("/ball/ball_state").build().await?;
    assert!(dimensions.wait_for_subscribers(1, TIMEOUT).await);
    assert!(balls.wait_for_subscribers(1, TIMEOUT).await);
    let time = node.clock().now() - Duration::from_millis(10);
    dimensions.publish(time, &FieldDimensions::SPL_2025).await?;
    wait_for(&mut scene, &context, |data| data.field_dimensions).await?;

    for x in [1, 2] {
        let ball = BallState {
            ball_in_field: point![x as f32, 0.0],
            ..BallState::new_at_center(Isometry2::identity())
        };
        balls
            .publish(time + Duration::from_millis(x), &Some(ball))
            .await?;
        let data = wait_for(&mut scene, &context, |data| {
            (data.ball == Some(ball)).then_some(data)
        })
        .await
        .wrap_err("waiting for ball without a localization estimate")?;
        assert!(data.field_dimensions.is_some());
        assert!(data.errors.is_empty(), "{:?}", data.errors);
    }
    Ok(())
}
