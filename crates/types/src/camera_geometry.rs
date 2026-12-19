use std::time::Duration;

use coordinate_systems::{Camera, Robot};
use linear_algebra::Isometry3;
use projection::{camera_matrix::CameraMatrix, intrinsic::Intrinsic};
use ros_z::{cache::Cache, time::Time};
use serde::{Deserialize, Serialize};

/// Calibrated camera geometry relative to the body, independent of ground contact.
/// The timestamp comes from the kinematics sample, not the time of publication.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, ros_z::Message)]
pub struct CameraGeometry {
    pub robot_to_camera: Isometry3<Robot, Camera>,
    pub intrinsics: Intrinsic,
}

impl From<&CameraMatrix> for CameraGeometry {
    fn from(camera: &CameraMatrix) -> Self {
        Self {
            robot_to_camera: camera.head_to_camera * camera.robot_to_head,
            intrinsics: camera.intrinsics,
        }
    }
}

pub fn camera_geometry_at(
    cameras: &Cache<CameraGeometry>,
    time: Time,
    max_gap: Duration,
) -> Option<CameraGeometry> {
    let (before_time, before) = cameras.get_before_with_stamp(time)?;
    let (after_time, after) = cameras.get_after_with_stamp(time)?;
    interpolate_camera_geometry((before_time, &before), (after_time, &after), time, max_gap)
}

/// Require valid samples bracketing the requested time to avoid extrapolating head motion.
pub fn interpolate_camera_geometry(
    (before_time, before): (Time, &CameraGeometry),
    (after_time, after): (Time, &CameraGeometry),
    time: Time,
    max_gap: Duration,
) -> Option<CameraGeometry> {
    if time < before_time || time > after_time {
        return None;
    }
    let gap = after_time.duration_since(before_time);
    if gap > max_gap || before.intrinsics != after.intrinsics {
        return None;
    }
    for camera in [before, after] {
        if !camera.intrinsics.is_valid()
            || !camera
                .robot_to_camera
                .inner
                .to_homogeneous()
                .iter()
                .all(|v| v.is_finite())
        {
            return None;
        }
    }
    if gap.is_zero() {
        return Some(*before);
    }
    let fraction = time.duration_since(before_time).as_secs_f32() / gap.as_secs_f32();
    // Use camera-to-body poses to rotate about the physical camera origin.
    let a = before.robot_to_camera.inner.inverse();
    let b = after.robot_to_camera.inner.inverse();
    let mut rotation = a.rotation.slerp(&b.rotation, fraction);
    rotation.renormalize();
    let pose = nalgebra::Isometry3::from_parts(
        a.translation
            .vector
            .lerp(&b.translation.vector, fraction)
            .into(),
        rotation,
    );
    Some(CameraGeometry {
        robot_to_camera: Isometry3::wrap(pose.inverse()),
        intrinsics: before.intrinsics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_sweep_interpolates_within_compatible_brackets() {
        let sample = |angle| CameraGeometry {
            robot_to_camera: Isometry3::wrap(
                nalgebra::Isometry3::from_parts(
                    nalgebra::Translation3::new(0.05, 0.0, 0.25),
                    nalgebra::UnitQuaternion::from_euler_angles(0.0, angle, 0.0),
                )
                .inverse(),
            ),
            ..Default::default()
        };
        let before = (Time::from_nanos(0), &sample(0.0));
        let after = (Time::from_nanos(10_000_000), &sample(0.2));
        let late = (Time::from_nanos(30_000_000), &sample(0.2));
        let max_gap = Duration::from_millis(20);
        let middle =
            interpolate_camera_geometry(before, after, Time::from_nanos(5_000_000), max_gap)
                .unwrap();
        let expected = sample(0.1);
        assert!(
            (middle.robot_to_camera.inner.to_homogeneous()
                - expected.robot_to_camera.inner.to_homogeneous())
            .norm()
                < 1e-6,
            "actual: {:?}, expected: {:?}",
            middle,
            expected
        );
        assert!(
            interpolate_camera_geometry(before, after, Time::from_nanos(11_000_000), max_gap)
                .is_none()
        );
        assert!(
            interpolate_camera_geometry(before, late, Time::from_nanos(5_000_000), max_gap)
                .is_none()
        );
        assert_eq!(
            interpolate_camera_geometry(before, before, before.0, max_gap),
            Some(*before.1)
        );
        let mut changed = *after.1;
        changed.intrinsics.focals.x += 1.0;
        assert!(
            interpolate_camera_geometry(
                before,
                (after.0, &changed),
                Time::from_nanos(5_000_000),
                max_gap
            )
            .is_none()
        );
        assert!(
            interpolate_camera_geometry(
                before,
                late,
                Time::from_nanos(5_000_000),
                Duration::from_millis(30),
            )
            .is_some()
        );
    }
}
