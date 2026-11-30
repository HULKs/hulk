use booster::ImuState;
use color_eyre::{Result, eyre::ensure};
use coordinate_systems::{ImuReference, Robot};
use linear_algebra::Orientation3;
use nalgebra::{Isometry3, UnitQuaternion, Vector3};
use ros_z::time::Time;
use types::localization::{LocalizationEstimate, LocalizationStatus};

use crate::{Localization3dParameters, ekf::State};

pub struct Motion {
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
