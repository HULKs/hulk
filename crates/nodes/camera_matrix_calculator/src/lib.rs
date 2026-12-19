use std::{future::Future, pin::Pin, sync::Arc};

use color_eyre::{Result, eyre::ensure};
use coordinate_systems::{Head, LeftCamera, LeftCameraPixel};
use kinematics::forward::head_to_camera;
use linear_algebra::{Isometry3, Rotation3};
use projection::{CameraMatrix, Pinhole};
use ros_z::{
    prelude::*,
    pubsub::Received,
    qos::{QosDurability, QosHistory},
    time::Time,
};
use ros2::sensor_msgs::camera_info::CameraInfo;
use types::parameters::CameraMatrixParameters;

pub fn run_boxed(ctx: Arc<Context>) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
    Box::pin(run(ctx))
}

async fn run(ctx: Arc<Context>) -> Result<()> {
    let node = ctx.create_node("camera_matrix_calculator").build().await?;
    let parameters =
        node.bind_parameter_as::<CameraMatrixParameters>("camera_matrix_calculator")?;
    let mut updates = parameters.subscribe();
    let qos = QosProfile {
        durability: QosDurability::TransientLocal,
        history: QosHistory::from_depth(1),
        ..Default::default()
    };
    let calibration = node
        .subscriber::<CameraInfo>("inputs/camera_info")
        .qos(qos)
        .build()
        .await?;
    let left_pub = node
        .publisher::<CameraMatrix<Head, LeftCameraPixel>>("head_to_left_camera_pixel")
        .qos(qos)
        .build()
        .await?;

    let mut info: Option<Received<CameraInfo>> = None;
    loop {
        tokio::select! {
            biased;
            changed = updates.changed() => changed?,
            received = calibration.recv_with_metadata() => {
                let received = received?;
                if info.as_ref().is_some_and(|last| received.source_time < last.source_time) {
                    continue;
                }
                info = Some(received);
            }
        }
        let Some(info) = &info else { continue };
        let snapshot = updates.borrow_and_update().clone();
        // A delayed calibration sample cannot make newer parameters effective retroactively.
        let stamp = if snapshot.revision == 0 {
            info.source_time
        } else {
            let time = snapshot.committed_at;
            let committed_at = Time::from_nanos(time.sec * 1_000_000_000 + i64::from(time.nanosec));
            info.source_time.max(committed_at)
        };
        match compute_camera(snapshot.typed(), info) {
            Ok(camera) => left_pub.publish(stamp, &camera).await?,
            Err(error) => tracing::warn!(%error, "Ignoring invalid camera calibration"),
        }
    }
}

fn compute_camera(
    parameters: &CameraMatrixParameters,
    info: &CameraInfo,
) -> Result<CameraMatrix<Head, LeftCameraPixel>> {
    Ok(CameraMatrix::new(
        corrected_head_to_camera(parameters)?,
        Pinhole::try_from(info)?,
    ))
}

fn corrected_head_to_camera(
    parameters: &CameraMatrixParameters,
) -> Result<Isometry3<Head, LeftCamera>> {
    let angles = parameters.correction_in_camera;
    ensure!(
        parameters.camera_to_head_pitch.is_finite() && angles.inner.iter().all(|v| v.is_finite()),
        "invalid camera mounting angles"
    );
    let correction =
        Rotation3::<LeftCamera, LeftCamera>::from_euler_angles(angles.x(), angles.y(), angles.z());
    Ok(correction * head_to_camera(parameters.camera_to_head_pitch.to_radians()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use linear_algebra::vector;

    fn camera_info() -> CameraInfo {
        CameraInfo {
            p: [
                200.0, 0.0, 100.0, 4.0, 0.0, 210.0, 80.0, 0.0, 0.0, 0.0, 1.0, 0.0,
            ],
            ..Default::default()
        }
    }

    #[test]
    fn mount_correction_is_in_the_optical_frame() -> Result<()> {
        let parameters = CameraMatrixParameters {
            camera_to_head_pitch: -12.0,
            correction_in_camera: vector![0.1, -0.2, 0.3],
        };
        let camera = compute_camera(&parameters, &camera_info())?;
        let correction = Rotation3::<LeftCamera, LeftCamera>::from_euler_angles(0.1, -0.2, 0.3);
        let expected = correction * head_to_camera(-12.0_f32.to_radians());
        assert_eq!(camera.extrinsic, expected);
        Ok(())
    }

    #[test]
    fn rejects_invalid_calibration() {
        for (index, value) in [(0, 0.0), (5, f64::NAN), (10, 0.0)] {
            let mut info = camera_info();
            info.p[index] = value;
            assert!(compute_camera(&Default::default(), &info).is_err());
        }
    }
}
