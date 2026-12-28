use std::{sync::Arc, time::Duration};

use camera_lookup::{interpolate_robot_camera, interpolation_fraction};
use color_eyre::{Result, eyre::OptionExt};
use coordinate_systems::{Ground, Head, LeftCameraPixel, Robot};
use kinematics::robot_kinematics::RobotKinematics;
use linear_algebra::Isometry3;
use projection::CameraMatrix;
use ros_z::time::Time;
use ros_z_debug::{
    SampleRecord,
    query::{Bracket, Frame, FrameQuery, Input, topic},
};

pub(super) type HeadCamera = CameraMatrix<Head, LeftCameraPixel>;
pub(super) type RobotCamera = CameraMatrix<Robot, LeftCameraPixel>;
pub(super) type GroundTransform = Option<Isometry3<Ground, Robot>>;

pub(super) fn ground_at(
    [(start, before), (end, after)]: [(Time, &GroundTransform); 2],
    time: Time,
    max_gap: Duration,
) -> Option<Isometry3<Ground, Robot>> {
    let fraction = interpolation_fraction(start, end, time, max_gap)?;
    let transform = before
        .as_ref()?
        .inner
        .lerp_slerp(&after.as_ref()?.inner, fraction);
    transform
        .to_homogeneous()
        .iter()
        .all(|v| v.is_finite())
        .then_some(Isometry3::wrap(transform))
}

pub(super) struct CameraInputs {
    calibration: Input<Option<Arc<SampleRecord<HeadCamera>>>>,
    kinematics: Input<Option<Bracket<RobotKinematics>>>,
    max_gap: Duration,
}

impl CameraInputs {
    pub(super) fn new(query: &mut FrameQuery) -> Self {
        Self::with_gap(query, Duration::from_millis(200))
    }

    pub(super) fn with_gap(query: &mut FrameQuery, max_gap: Duration) -> Self {
        Self {
            calibration: query.include(
                topic::<HeadCamera>("head_to_left_camera_pixel")
                    .latched()
                    .latest(),
            ),
            kinematics: query.prefer(topic::<RobotKinematics>("robot_kinematics").bracket(max_gap)),
            max_gap,
        }
    }

    pub(super) fn get(&self, frame: &Frame) -> Result<Option<RobotCamera>> {
        let (Some(time), Some(camera)) = (frame.time(), frame.get(self.calibration)?) else {
            return Ok(None);
        };
        let Some(poses) = frame.get(self.kinematics)? else {
            return Ok(None);
        };
        camera_at(camera.value, endpoints(&poses), time, self.max_gap).map(Some)
    }
}

fn camera_at(
    camera: HeadCamera,
    poses: [(Time, &RobotKinematics); 2],
    time: Time,
    max_gap: Duration,
) -> Result<RobotCamera> {
    interpolate_robot_camera(camera, poses, time, max_gap)
        .ok_or_eyre("invalid calibration or kinematics")
}

pub(super) fn endpoints<T>(bracket: &Bracket<T>) -> [(Time, &T); 2] {
    [&bracket.before, &bracket.after].map(|r| (r.source_time, &r.value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::tests::raw_sample;
    use linear_algebra::{Isometry3, vector};
    use ros_z_debug::query::decode_record;

    #[test]
    fn camera_interpolation_preserves_endpoints_and_requires_valid_calibration() {
        let pose = |x: f32| {
            let mut pose = RobotKinematics::default();
            pose.head.head_to_robot = Isometry3::from_translation(vector![-x, 0.0, 0.0]);
            pose
        };
        let gap = Duration::from_nanos(20);
        let valid = HeadCamera::default();
        let bracket = [
            (Time::from_nanos(10), &pose(2.0)),
            (Time::from_nanos(30), &pose(6.0)),
        ];
        assert!(camera_at(valid, [bracket[0]; 2], bracket[0].0, gap).is_ok());
        let before = Some(Isometry3::from_translation(vector![0.0, 0.0, -1.0]));
        let after = Some(Isometry3::from_translation(vector![0.0, 0.0, -3.0]));
        let ground = [
            (Time::from_nanos(10), &before),
            (Time::from_nanos(30), &after),
        ];
        for (nanos, expected) in [(10, 2.0), (20, 4.0), (30, 6.0)] {
            let time = Time::from_nanos(nanos);
            let camera = camera_at(valid, bracket, time, gap).unwrap()
                * ground_at(ground, time, gap).unwrap();
            assert_eq!(camera.extrinsic.inner.translation.x, expected);
            assert_eq!(camera.extrinsic.inner.translation.z, -expected / 2.0);
        }
        for (nanos, limit) in [(9, gap), (31, gap), (20, Duration::from_nanos(19))] {
            let time = Time::from_nanos(nanos);
            assert!(camera_at(valid, bracket, time, limit).is_err());
            assert!(ground_at(ground, time, limit).is_none());
        }
        let mut invalid = HeadCamera::default();
        invalid.intrinsic.focals.x = 0.0;

        let error = camera_at(invalid, bracket, Time::from_nanos(20), gap).unwrap_err();
        assert_eq!(error.to_string(), "invalid calibration or kinematics");
    }

    #[test]
    fn ground_interpolation_uses_source_time_and_requires_two_valid_poses() -> Result<()> {
        let time = Time::from_nanos(15);
        let gap = Duration::from_nanos(20);
        let interpolate = |before: GroundTransform, after: GroundTransform| -> Result<_> {
            let record = |id, source_time, value: GroundTransform| {
                let sample =
                    raw_sample("/ground_to_robot", id, id as i64 * 100, source_time, &value);
                decode_record(&sample.record, &sample.topic)
            };
            let samples = Bracket {
                before: record(1, 10, before)?,
                after: record(2, 30, after)?,
            };
            Ok(ground_at(endpoints(&samples), time, gap))
        };
        let pose = |z| Some(Isometry3::from_translation(vector![0.0, 0.0, z]));
        assert_eq!(
            interpolate(pose(-1.0), pose(-3.0))?
                .unwrap()
                .translation()
                .z(),
            -1.5
        );
        assert!(interpolate(None, pose(-3.0))?.is_none());
        assert!(interpolate(pose(-1.0), None)?.is_none());
        assert!(interpolate(pose(f32::NAN), pose(-3.0))?.is_none());
        Ok(())
    }
}
