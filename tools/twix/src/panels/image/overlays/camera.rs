use std::{sync::Arc, time::Duration};

use camera_lookup::{interpolate_robot_camera, interpolation_fraction};
use color_eyre::Result;
use coordinate_systems::{Ground, Head, LeftCameraPixel, Robot};
use kinematics::robot_kinematics::RobotKinematics;
use linear_algebra::Isometry3;
use projection::CameraMatrix;
use ros_z::{
    qos::{QosDurability, QosProfile},
    time::Time,
};
use ros_z_debug::{
    ObservationPolicy, SampleRecord,
    query::{TemporalMatch, TimeProjection, plan::Selection},
};

use super::super::inputs::{OverlayInput, OverlayInputs};

type HeadCamera = CameraMatrix<Head, LeftCameraPixel>;
type RobotCamera = CameraMatrix<Robot, LeftCameraPixel>;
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

pub(super) fn camera_inputs(max_gap: Duration) -> [OverlayInput; 2] {
    let mut calibration = OverlayInput::new::<HeadCamera>(
        "head_to_left_camera_pixel",
        Selection::latest(),
        TimeProjection::SourceTime,
    );
    calibration.source.live_policy = ObservationPolicy::default().with_subscriber_qos(QosProfile {
        durability: QosDurability::TransientLocal,
        ..Default::default()
    });
    [
        calibration,
        OverlayInput::new::<RobotKinematics>(
            "robot_kinematics",
            Selection::Bracket { max_gap },
            TimeProjection::SourceTime,
        ),
    ]
}

pub(super) fn endpoints<T>(
    samples: &TemporalMatch<Arc<SampleRecord<T>>>,
) -> Option<[(Time, &T); 2]> {
    let records = match samples {
        TemporalMatch::Exact(record) => [record; 2],
        TemporalMatch::Bracket { before, after } => [before, after],
        TemporalMatch::Before(_) => return None,
    };
    Some(records.map(|record| (record.source_time, &record.value)))
}

pub(super) fn robot_camera_at(
    inputs: &mut OverlayInputs,
    time: Time,
    max_gap: Duration,
) -> Result<Option<RobotCamera>> {
    let Some(calibration) = inputs.decode::<HeadCamera>(0, time)? else {
        return Ok(None);
    };
    let Some(kinematics) = inputs.decode::<RobotKinematics>(1, time)? else {
        return Ok(None);
    };
    Ok(endpoints(&kinematics).and_then(|samples| {
        interpolate_robot_camera(calibration.last().value, samples, time, max_gap)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::image::tests::raw_sample;
    use linear_algebra::{Isometry3, vector};
    use ros_z_debug::query::plan::State;

    #[test]
    fn camera_interpolation_preserves_endpoints_and_requires_valid_calibration() -> Result<()> {
        let record = |x: f32, nanos| {
            let mut pose = RobotKinematics::default();
            pose.head.head_to_robot = Isometry3::from_translation(vector![-x, 0.0, 0.0]);
            raw_sample("/robot_kinematics", nanos as u64, nanos, nanos, &pose)
        };
        let calibration = |id, camera: HeadCamera| {
            State::Ready(vec![raw_sample(
                "/head_to_left_camera_pixel",
                id,
                1,
                1,
                &camera,
            )])
        };
        let mut inputs = OverlayInputs::default();
        let gap = Duration::from_nanos(20);
        let valid = calibration(1, HeadCamera::default());
        inputs.update(&[valid.clone(), State::Ready(vec![record(2.0, 10)])]);
        assert!(robot_camera_at(&mut inputs, Time::from_nanos(10), gap)?.is_some());
        let bracket = State::Ready(vec![record(2.0, 10), record(6.0, 30)]);
        inputs.update(&[valid, bracket.clone()]);
        let before = Some(Isometry3::from_translation(vector![0.0, 0.0, -1.0]));
        let after = Some(Isometry3::from_translation(vector![0.0, 0.0, -3.0]));
        let ground = [
            (Time::from_nanos(10), &before),
            (Time::from_nanos(30), &after),
        ];
        for (nanos, expected) in [(10, 2.0), (20, 4.0), (30, 6.0)] {
            let time = Time::from_nanos(nanos);
            let camera = robot_camera_at(&mut inputs, time, gap)?.unwrap()
                * ground_at(ground, time, gap).unwrap();
            assert_eq!(camera.extrinsic.inner.translation.x, expected);
            assert_eq!(camera.extrinsic.inner.translation.z, -expected / 2.0);
        }
        for (nanos, limit) in [(9, gap), (31, gap), (20, Duration::from_nanos(19))] {
            let time = Time::from_nanos(nanos);
            assert!(robot_camera_at(&mut inputs, time, limit)?.is_none());
            assert!(ground_at(ground, time, limit).is_none());
        }
        let mut invalid = HeadCamera::default();
        invalid.intrinsic.focals.x = 0.0;
        inputs.update(&[calibration(2, invalid), bracket]);
        assert!(robot_camera_at(&mut inputs, Time::from_nanos(20), gap)?.is_none());
        Ok(())
    }

    #[test]
    fn ground_interpolation_uses_source_time_and_requires_two_valid_poses() -> Result<()> {
        let time = Time::from_nanos(15);
        let gap = Duration::from_nanos(20);
        let interpolate = |before: GroundTransform, after: GroundTransform| -> Result<_> {
            let mut inputs = OverlayInputs::default();
            inputs.update(&[State::Ready(vec![
                raw_sample("/ground_to_robot", 1, 100, 10, &before),
                raw_sample("/ground_to_robot", 2, 200, 30, &after),
            ])]);
            let samples = inputs.decode::<GroundTransform>(0, time)?.unwrap();
            Ok(ground_at(endpoints(&samples).unwrap(), time, gap))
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
