use std::time::Duration;

use booster::ImuState;
use field_mark_association::{
    AssociationInput, AssociationMap, FieldMarkAssociationParameters, find_detected_visual_features,
};
use kinematics::robot_kinematics::RobotKinematics;
use linear_algebra::Orientation3;
use ros_z::time::Time;
use types::{
    camera_geometry::CameraGeometry,
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, LocalizationState},
    odometry::KinematicOdometryDelta,
    time_wrapper::TimeWrapper,
    visual_localization::{GlobalLocalizationDebug, VisualLocalizationFrame},
};

use super::{Detections, Measurements};
use crate::{
    Localization3dParameters,
    ekf_tracking::{Motion, Tracking},
    initial_robot_to_local_from_imu,
};

const UNSUPPORTED_FOOT_INTERVAL: Duration = Duration::from_millis(50);

pub(super) struct Processor {
    pub tracker: Tracking,
    epoch_start: Time,
    committed: Option<Time>,
    late: u64,
    last_foot: Option<Time>,
    latest_feet: Option<TimeWrapper<RobotKinematics>>,
    updated: bool,
    measurements: usize,
}

#[derive(Default)]
pub(super) struct VisualOutput {
    pub frame: Option<TimeWrapper<VisualLocalizationFrame>>,
    pub debug: Option<GlobalLocalizationDebug>,
}

impl Processor {
    pub fn new(time: Time) -> Self {
        Self {
            tracker: Tracking::new(time, 0),
            epoch_start: time,
            committed: None,
            late: 0,
            last_foot: None,
            latest_feet: None,
            updated: false,
            measurements: 0,
        }
    }

    pub fn start_epoch(&mut self, time: Time) {
        let epoch = self.tracker.status.epoch.wrapping_add(1);
        *self = Self::new(time);
        self.tracker.status.epoch = epoch;
    }

    fn restart_motion(&mut self, time: Time) {
        self.tracker.restart_motion(time);
        // Fresh kinematics can seed the replacement trajectory at this same timestamp.
        self.last_foot = None;
    }

    fn check_timeout(&mut self, now: Time, p: &Localization3dParameters) -> bool {
        if self
            .tracker
            .deadline(p)
            .is_some_and(|deadline| deadline <= now)
        {
            self.tracker.lost(now);
            return true;
        }
        false
    }

    fn accept(&mut self, time: Time, now: Time, timeout: Duration) -> bool {
        if time < self.epoch_start || time > now {
            return false;
        }
        if self.committed.is_some_and(|last| time <= last) {
            self.late += 1;
            if self.late.is_power_of_two() {
                tracing::warn!(?time, committed = ?self.committed, late = self.late, "input arrived after EKF watermark");
            }
            return false;
        }
        self.committed = Some(time);
        time.saturating_add(timeout) > now
    }

    fn advance(&mut self, time: Time, imu: Option<ImuState>, p: &Localization3dParameters) {
        if let Some(motion) = &mut self.tracker.motion
            && let Err(error) = motion.advance(time, imu, p)
        {
            tracing::warn!(%error, ?time, imu_time = ?motion.imu_time, "restarting local trajectory");
            self.restart_motion(time);
        }
        if self.tracker.motion.is_none()
            && let Some(imu) = imu
            && let Some(feet) = &self.latest_feet
            && time.abs_diff(feet.time) <= p.timing.startup_kinematics_freshness
        {
            let pose = initial_robot_to_local_from_imu(&imu, &feet.inner)
                .inner
                .cast::<f64>();
            if pose.to_homogeneous().iter().all(|v| v.is_finite()) {
                self.tracker.motion = Some(Motion::new(time, imu, pose, p));
            }
        }
    }

    fn observe_legs(&mut self, time: Time, legs: Option<KinematicOdometryDelta>) {
        let Some(motion) = &mut self.tracker.motion else {
            return;
        };
        let supported = legs
            .as_ref()
            .is_some_and(|delta| motion.filter.kinematic_noise_for(delta).is_some());
        if (supported
            || self
                .last_foot
                .is_none_or(|last| time.abs_diff(last) >= UNSUPPORTED_FOOT_INTERVAL))
            && let Some(feet) = &self.latest_feet
            && feet.time == time
        {
            let feet = [
                feet.inner.left_leg.sole_to_robot.inner.translation.vector,
                feet.inner.right_leg.sole_to_robot.inner.translation.vector,
            ];
            motion
                .filter
                .observe_feet(feet.map(|foot| foot.cast()), supported);
            self.last_foot = Some(time);
        }
        if let Some(legs) = legs {
            motion.filter.observe_kinematic_odometry(legs);
        }
    }

    pub fn process(
        &mut self,
        time: Time,
        now: Time,
        (imu, objects, legs, vo, feet): Measurements,
        p: &Localization3dParameters,
        camera: impl FnOnce() -> Option<CameraGeometry>,
        associate: impl FnOnce(&Tracking, Detections, CameraGeometry) -> Option<VisualOutput>,
    ) -> Option<VisualOutput> {
        if !self.accept(time, now, p.tracking_timeout) {
            return None;
        }
        self.check_timeout(now, p);
        let imu = imu.filter(|imu| {
            imu.angular_velocity
                .inner
                .iter()
                .chain(imu.roll_pitch_yaw.inner.iter())
                .chain(imu.linear_acceleration.inner.iter())
                .all(|v| v.is_finite())
        });
        let feet = feet.filter(|feet| feet.time == time);
        self.measurements += [
            imu.is_some(),
            objects.is_some(),
            legs.is_some(),
            vo.is_some(),
            feet.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count();
        if let Some(feet) = feet {
            self.latest_feet = Some(feet);
        }
        self.advance(time, imu, p);
        self.observe_legs(time, legs);
        let motion = self.tracker.motion.as_mut()?;
        let camera = (objects.is_some() || vo.is_some()).then(camera).flatten();
        if let Some(vo) = vo {
            motion.filter.observe_visual_odometry(vo, camera);
        }
        let mut output = objects.zip(camera).and_then(|(objects, camera)| {
            self.tracker.refresh_heading(p);
            associate(&self.tracker, objects, camera)
        });
        if let Some(frame) = output.as_mut().and_then(|output| output.frame.as_mut()) {
            self.tracker.visual(&mut frame.inner, p);
        }
        self.updated = true;
        if self
            .tracker
            .motion
            .as_ref()
            .is_some_and(|motion| !motion.filter.finite())
        {
            tracing::warn!("nonfinite EKF state; restarting local trajectory");
            self.restart_motion(time);
        }
        output
    }

    pub fn finish_batch(
        &mut self,
        now: Time,
        p: &Localization3dParameters,
    ) -> Option<(LocalizationEstimate, usize)> {
        let updated = std::mem::take(&mut self.updated);
        let measurements = std::mem::take(&mut self.measurements);
        self.tracker.refresh_heading(p);
        let timed_out = self.check_timeout(now, p);
        let motion = self.tracker.motion.as_ref()?;
        if !updated && !timed_out {
            return None;
        }
        // A newer non-IMU sample can advance the filter with a stale held IMU.
        if motion.imu_time.saturating_add(p.tracking_timeout) <= now {
            return None;
        }
        Some((motion.estimate(&self.tracker.status), measurements))
    }
}

pub(super) fn associate(
    tracker: &Tracking,
    map: &mut AssociationMap,
    objects: Detections,
    camera: CameraGeometry,
    field: &FieldDimensions,
    parameters: &FieldMarkAssociationParameters,
) -> VisualOutput {
    let Some(motion) = &tracker.motion else {
        return VisualOutput::default();
    };
    let status = &tracker.status;
    let time = motion.filter.time();
    let tracking = if status.state == LocalizationState::Tracking {
        motion.filter.field_estimate()
    } else {
        None
    };
    let features = find_detected_visual_features(&objects);
    let input = AssociationInput {
        status,
        attitude: Some(Orientation3::wrap(motion.attitude().inner.cast())),
        tracking: tracking.as_ref(),
        visual_features: &features,
        robot_to_camera: camera.robot_to_camera,
        camera_intrinsic: camera.intrinsics,
        field_dimensions: field,
        time,
    };
    let Some(result) = map.associate(input, parameters) else {
        return VisualOutput::default();
    };
    let frame = VisualLocalizationFrame {
        epoch: status.epoch,
        generation: status.generation,
        source: result.source,
        robot_to_camera: camera.robot_to_camera,
        camera_intrinsic: camera.intrinsics,
        associations: result.associations,
    };
    VisualOutput {
        frame: Some(TimeWrapper { time, inner: frame }),
        debug: result.debug,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::parameters;
    use types::localization::LocalizationState;

    fn ms(value: i64) -> Time {
        Time::from_nanos(value * 1_000_000)
    }

    fn feed(processor: &mut Processor, time: Time, now: Time, imu: Option<ImuState>, feet: bool) {
        let feet = feet.then(|| TimeWrapper {
            time,
            inner: RobotKinematics::default(),
        });
        let inputs = (imu, None, None, None, feet);
        let _ = processor.process(time, now, inputs, &parameters(), || None, |_, _, _| None);
    }

    fn seeded() -> Processor {
        let mut node = Processor::new(ms(0));
        feed(&mut node, ms(0), ms(0), Some(ImuState::default()), true);
        assert!(node.finish_batch(ms(0), &parameters()).is_some());
        node
    }

    #[test]
    fn startup_rejects_nonfinite_imu_and_stale_feet() {
        let mut node = Processor::new(ms(0));
        let mut invalid = ImuState::default();
        invalid.angular_velocity.inner.x = f32::NAN;
        feed(&mut node, ms(0), ms(0), Some(invalid), true);
        assert!(node.tracker.motion.is_none());
        let stale = ms(1).saturating_add(parameters().timing.startup_kinematics_freshness);
        feed(&mut node, stale, stale, Some(ImuState::default()), false);
        assert!(node.tracker.motion.is_none());
    }

    #[test]
    fn imu_gap_reseeds_from_fresh_kinematics_at_the_same_timestamp() {
        let mut processor = seeded();
        let gap = ms(1).saturating_add(parameters().timing.max_imu_gap);
        feed(&mut processor, gap, gap, Some(ImuState::default()), true);
        assert_eq!(processor.tracker.status.generation, 1);
        assert!(processor.finish_batch(gap, &parameters()).is_some());
    }

    #[test]
    fn new_epoch_discards_motion_and_cached_feet() {
        let mut processor = seeded();
        processor.start_epoch(ms(2));
        feed(&mut processor, ms(1), ms(1), None, true);
        let imu = ImuState::default();
        feed(&mut processor, ms(2), ms(2), Some(imu), false);
        assert_eq!(processor.tracker.status.epoch, 1);
        assert!(processor.tracker.motion.is_none());
    }

    #[test]
    fn shortened_visual_timeout_republishes_fresh_motion_once() {
        let mut p = parameters();
        let mut processor = seeded();
        processor.tracker.status.state = LocalizationState::Tracking;
        assert!(processor.finish_batch(ms(50), &p).is_none());
        p.visual_tracking_timeout = Duration::from_millis(50);
        assert!(processor.finish_batch(ms(50), &p).is_some());
        assert_eq!(processor.tracker.status.state, LocalizationState::LostTrack);
        assert!(processor.finish_batch(ms(51), &p).is_none());
    }

    #[test]
    fn imu_timeout_marks_lost_without_republishing_stale_motion() {
        let p = parameters();
        let deadline = ms(0).saturating_add(p.tracking_timeout);
        for with_feet in [false, true] {
            let mut processor = seeded();
            processor.tracker.status.state = LocalizationState::Tracking;
            if with_feet {
                feed(&mut processor, ms(1), deadline, None, true);
                assert_eq!(processor.tracker.status.state, LocalizationState::LostTrack);
            }
            assert!(processor.finish_batch(deadline, &p).is_none());
            assert_eq!(processor.tracker.status.state, LocalizationState::LostTrack);
        }
    }

    #[test]
    fn only_confirmed_acquisition_publishes_canonical_marks() -> Result<(), &'static str> {
        let mut p = parameters();
        let mut processor = Processor::new(ms(0));
        let pose = nalgebra::Isometry3::translation(0.0, 0.0, 1.0);
        processor.tracker.motion = Some(Motion::new(ms(0), ImuState::default(), pose, &p));
        let mut raw = crate::test_support::image();
        // Positive field x forces startup to choose the opposite field half.
        for mark in &mut raw.associations {
            mark.field_point.inner.x += 2.0;
        }
        let detections = || (None, Some(vec![]), None, None, None);
        let camera = || Some(CameraGeometry::default());
        for (time, state, sign) in [
            (ms(1), LocalizationState::Startup, 1.0_f32),
            (ms(2), LocalizationState::Tracking, -1.0),
        ] {
            let inner = raw.clone();
            let frame = Some(TimeWrapper { time, inner });
            let frame = processor
                .process(time, time, detections(), &p, camera, |_, _, _| {
                    Some(VisualOutput { frame, debug: None })
                })
                .and_then(|output| output.frame)
                .ok_or("missing visual frame")?;
            assert_eq!(processor.tracker.status.state, state);
            assert_eq!(frame.inner.associations.len(), raw.associations.len());
            for (published, original) in frame.inner.associations.iter().zip(&raw.associations) {
                assert_eq!(published.detection, original.detection);
                let expected = original.field_point.inner.coords * sign;
                assert_eq!(published.field_point.inner.coords, expected);
            }
        }

        p.max_heading_error *= 0.5;
        let mut matcher_threshold = None;
        let _ = processor.process(ms(3), ms(3), detections(), &p, camera, |tracker, _, _| {
            matcher_threshold = tracker.status.heading.map(|h| h.max_error);
            None
        });
        assert_eq!(matcher_threshold, Some(p.max_heading_error));
        Ok(())
    }
}
