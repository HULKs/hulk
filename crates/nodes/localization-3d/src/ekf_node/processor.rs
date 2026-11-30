use std::time::Duration;

use booster::ImuState;
use kinematics::robot_kinematics::RobotKinematics;
use ros_z::time::Time;
use types::{
    camera_geometry::CameraGeometry, localization::LocalizationEstimate,
    odometry::KinematicOdometryDelta, time_wrapper::TimeWrapper,
};

use super::Measurements;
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
        (imu, _objects, legs, vo, feet): Measurements,
        p: &Localization3dParameters,
        camera: impl FnOnce() -> Option<CameraGeometry>,
    ) {
        if !self.accept(time, now, p.tracking_timeout) {
            return;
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
        if let Some(feet) = feet {
            self.latest_feet = Some(feet);
        }
        self.advance(time, imu, p);
        self.observe_legs(time, legs);
        let Some(motion) = &mut self.tracker.motion else {
            return;
        };
        if let Some(vo) = vo {
            motion.filter.observe_visual_odometry(vo, camera());
        }
        self.updated = true;
        if !motion.filter.finite() {
            tracing::warn!("nonfinite EKF state; restarting local trajectory");
            self.restart_motion(time);
        }
    }

    pub fn finish_batch(
        &mut self,
        now: Time,
        p: &Localization3dParameters,
    ) -> Option<LocalizationEstimate> {
        let updated = std::mem::take(&mut self.updated);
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
        Some(motion.estimate(&self.tracker.status))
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
        processor.process(time, now, inputs, &parameters(), || None);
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
}
