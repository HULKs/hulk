//! Compose camera projections from timestamped ROS-Z samples.
use std::time::Duration;

use coordinate_systems::{Ground, Head, LeftCameraPixel, Robot};
use kinematics::robot_kinematics::RobotKinematics;
use linear_algebra::Isometry3;
use projection::CameraMatrix;
use ros_z::{cache::Cache, time::Time};

/// Return the kinematics timestamp so each filter can enforce its own age limit.
pub fn ground_camera_at(
    head: &Cache<CameraMatrix<Head, LeftCameraPixel>>,
    kinematics: &Cache<RobotKinematics>,
    ground: &Cache<Option<Isometry3<Robot, Ground>>>,
    time: Time,
) -> Option<(Time, CameraMatrix<Ground, LeftCameraPixel>)> {
    let camera = head.get_before(time)?;
    let (stamp, pose) = kinematics.get_nearest_with_stamp(time)?;
    let (ground_time, ground) = ground.get_nearest_with_stamp(stamp)?;
    if stamp.abs_diff(ground_time) > Duration::from_millis(20) {
        return None;
    }
    let robot_to_ground = (*ground)?;
    let robot = *camera * pose.head.head_to_robot.inverse();
    Some((stamp, robot * robot_to_ground.inverse()))
}

/// Apply the calibration effective at exposure to both ends of the bracket.
pub fn interpolate_robot_camera(
    camera: CameraMatrix<Head, LeftCameraPixel>,
    samples: [(Time, &RobotKinematics); 2],
    time: Time,
    max_gap: Duration,
) -> Option<CameraMatrix<Robot, LeftCameraPixel>> {
    let fraction = interpolation_fraction(samples[0].0, samples[1].0, time, max_gap)?;
    let [before, after] = samples.map(|(_, sample)| camera * sample.head.head_to_robot.inverse());
    before.interpolate_pose(after, fraction)
}

pub fn interpolation_fraction(
    start: Time,
    end: Time,
    time: Time,
    max_gap: Duration,
) -> Option<f32> {
    if !(start..=end).contains(&time) {
        return None;
    }
    let gap = end.duration_since(start);
    if gap > max_gap {
        return None;
    }
    if gap.is_zero() {
        return Some(0.0);
    }
    Some(time.duration_since(start).div_duration_f32(gap))
}
