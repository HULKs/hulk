use booster::ImuState;
use color_eyre::{Result, eyre::ensure};
use coordinate_systems::{Field, ImuReference, Local, Robot};
use linear_algebra::{Isometry2, Orientation2, Orientation3};
use nalgebra::{Isometry3, UnitQuaternion, Vector3};
use ros_z::time::Time;
use types::{
    localization::{
        HeadingConstraint, LocalizationEstimate, LocalizationState, LocalizationStatus,
    },
    visual_localization::{VisualAssociationSource, VisualLocalizationFrame},
};

use crate::{Localization3dParameters, alignment, ekf::State, heading::HeadingReference};

pub(super) struct Motion {
    pub imu_time: Time,
    imu: ImuState,
    angular_acceleration: linear_algebra::Vector3<Robot, f64>,
    pub filter: State,
}

impl Motion {
    pub fn new(
        time: Time,
        imu: ImuState,
        pose: Isometry3<f64>,
        p: &Localization3dParameters,
    ) -> Self {
        Self {
            imu_time: time,
            imu,
            angular_acceleration: linear_algebra::Vector3::zeros(),
            filter: State::new(time, linear_algebra::Isometry3::wrap(pose), p),
        }
    }

    pub fn advance(
        &mut self,
        time: Time,
        next: Option<ImuState>,
        p: &Localization3dParameters,
    ) -> Result<()> {
        ensure!(
            time.abs_diff(self.imu_time) <= p.timing.max_imu_gap,
            "held IMU sample exceeded maximum gap"
        );
        self.filter
            .predict(time, &self.imu, self.angular_acceleration)?;
        if let Some(next) = next {
            let dt = time.abs_diff(self.imu_time).as_secs_f64();
            if dt > 0.0 {
                self.angular_acceleration = linear_algebra::Vector3::wrap(
                    (next.angular_velocity.inner.cast::<f64>()
                        - self.imu.angular_velocity.inner.cast::<f64>())
                        / dt,
                );
                let rpy = next.roll_pitch_yaw.inner.cast::<f64>();
                let up =
                    UnitQuaternion::from_euler_angles(rpy.x, rpy.y, rpy.z).inverse() * Vector3::z();
                self.filter.observe_up(up, dt);
            }
            self.imu = next;
            self.imu_time = time;
        }
        Ok(())
    }

    pub fn attitude(&self) -> Orientation3<ImuReference, f64> {
        let rpy = self.imu.roll_pitch_yaw.inner.cast::<f64>();
        Orientation3::wrap(
            UnitQuaternion::from_euler_angles(rpy.x, rpy.y, rpy.z)
                * UnitQuaternion::from_scaled_axis(
                    self.imu.angular_velocity.inner.cast::<f64>()
                        * self.filter.time().abs_diff(self.imu_time).as_secs_f64(),
                ),
        )
    }

    pub fn estimate(&self, status: &LocalizationStatus) -> LocalizationEstimate {
        LocalizationEstimate {
            time: self.filter.time(),
            epoch: status.epoch,
            generation: status.generation,
            state: status.state,
            robot_to_local: self.filter.local_estimate(),
            robot_to_field: self.filter.field_estimate(),
        }
    }
}

pub(super) struct Tracking {
    pub status: LocalizationStatus,
    pub motion: Option<Motion>,
    heading: Option<HeadingReference>,
    // Use the first fit to pick the field half and check the next exposure. Don't publish it.
    candidate: Option<(Time, Isometry2<Local, Field, f64>)>,
}

impl Tracking {
    pub fn new(time: Time, epoch: u64) -> Self {
        Self {
            status: LocalizationStatus {
                time,
                epoch,
                generation: 0,
                state: LocalizationState::Startup,
                heading: None,
            },
            motion: None,
            heading: None,
            candidate: None,
        }
    }

    pub fn lost(&mut self, time: Time) {
        self.candidate = None;
        if self.status.state == LocalizationState::Tracking {
            self.status.time = time;
            self.status.state = LocalizationState::LostTrack;
            if let Some(reference) = &mut self.heading {
                reference.interrupt_tracking();
            }
        }
    }

    pub fn restart_motion(&mut self, time: Time) {
        self.lost(time);
        self.motion = None;
        self.status.generation = self.status.generation.wrapping_add(1);
    }

    pub fn refresh_heading(&mut self, p: &Localization3dParameters) {
        self.status.heading = self
            .heading
            .map(|reference| reference.snapshot(p.max_heading_error));
    }

    pub fn deadline(&self, p: &Localization3dParameters) -> Option<Time> {
        if self.status.state != LocalizationState::Tracking {
            return None;
        }
        Some(
            self.status
                .time
                .saturating_add(p.visual_tracking_timeout)
                .min(
                    self.motion
                        .as_ref()?
                        .imu_time
                        .saturating_add(p.tracking_timeout),
                ),
        )
    }

    fn visual_trial(
        &mut self,
        frame: &mut VisualLocalizationFrame,
        p: &Localization3dParameters,
    ) -> Option<(
        State,
        Orientation3<ImuReference, f64>,
        Option<HeadingConstraint>,
    )> {
        let motion = self.motion.as_ref()?;
        let filter = &motion.filter;
        let time = filter.time();
        let attitude = motion.attitude();
        let (roll, pitch, yaw) = attitude.euler_angles();
        let heading = self
            .status
            .heading
            .and_then(|reference| reference.at(time, Orientation2::new(yaw)));
        if self.status.state == LocalizationState::Tracking {
            let trial = filter.corrected_by_marks(frame, &p.visual)?;
            return Some((trial, attitude, heading));
        }

        if (self.status.state == LocalizationState::LostTrack
            && (time <= self.status.time || heading.is_none()))
            || !alignment::valid_visual_frame(frame, &p.visual)
            || !alignment::informative_landmarks(&frame.associations, &p.visual)
        {
            return None;
        }

        let prior = self
            .candidate
            .filter(|(first, _)| time > *first && time.abs_diff(*first) < p.visual_tracking_timeout)
            .map(|(_, alignment)| alignment.to_3d() * filter.robot_to_local);
        let field_pose = alignment::seed_alignment(
            frame,
            UnitQuaternion::from_euler_angles(roll, pitch, 0.0),
            heading,
            prior.map(|pose| Orientation2::new(pose.inner.rotation.euler_angles().2)),
            &p.visual,
        )?;
        if self.status.state == LocalizationState::Startup {
            let local = filter.local_estimate();
            let up = local.pose.inner.rotation.inverse() * Vector3::z();
            let variance = up.dot(&(local.covariance.fixed_view::<3, 3>(3, 3) * up));
            let difference = field_pose.inner.translation.z - local.pose.inner.translation.z;
            if difference.powi(2) > p.recovery_height_gate * (variance + p.model.foot_sigma.powi(2))
            {
                return None;
            }
        }

        let consistent = prior.is_some_and(|prior| {
            prior.inner.rotation.angle_to(&field_pose.inner.rotation) <= p.max_heading_error
                && alignment::reprojects(frame, prior, &p.visual)
        });
        let trial = filter.with_validated_alignment_frame(field_pose, frame, &p.visual)?;
        if !consistent {
            self.candidate = trial.local_to_field.map(|alignment| (time, alignment));
            return None;
        }
        Some((trial, attitude, heading))
    }

    pub fn visual(&mut self, frame: &mut VisualLocalizationFrame, p: &Localization3dParameters) {
        if frame.epoch != self.status.epoch || frame.generation != self.status.generation {
            return;
        }
        let acquiring = self.status.state != LocalizationState::Tracking;
        if acquiring && frame.source != VisualAssociationSource::Global {
            return;
        }
        // Seeding may flip field points. Publish them only with an accepted alignment.
        let mut seeded = acquiring.then(|| frame.clone());
        let Some((trial, attitude, heading)) =
            self.visual_trial(seeded.as_mut().unwrap_or(frame), p)
        else {
            return;
        };
        let Some(pose) = trial.field_pose() else {
            return;
        };
        let yaw = Orientation2::new(pose.inner.rotation.euler_angles().2);
        if heading.map_or(!acquiring, |constraint| !constraint.accepts(yaw))
            || (pose.inner.rotation.inverse() * Vector3::z())
                .angle(&(attitude.inner.inverse() * Vector3::z()))
                > p.max_tilt_error
            // Acquisition already gated the fitted pose on reprojection RMS.
            || (!acquiring && !alignment::reprojects(frame, pose, &p.visual))
        {
            return;
        }

        let Some(motion) = &mut self.motion else {
            return;
        };
        let time = trial.time();
        motion.filter = trial;
        if let Some(seeded) = seeded {
            *frame = seeded;
            // Discard hints tied to the old field alignment. The Local trajectory is still valid.
            self.status.generation = self.status.generation.wrapping_add(1);
            self.status.state = LocalizationState::Tracking;
            self.heading
                .get_or_insert_with(|| HeadingReference::new(time, yaw, attitude));
            self.candidate = None;
        } else if frame.source == VisualAssociationSource::Tracking
            && alignment::informative_landmarks(&frame.associations, &p.visual)
            && let Some(reference) = &mut self.heading
        {
            reference.observe_tracking(
                time,
                yaw,
                attitude,
                p.max_heading_reference_drift_per_second,
            );
        }
        self.status.time = time;
        self.refresh_heading(p);
    }
}
