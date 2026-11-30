use std::{ops::AddAssign, time::Duration};

use coordinate_systems::{Local, Robot};
use linear_algebra::{Isometry3, Vector3};
use nalgebra::SMatrix;
#[cfg(test)]
use nalgebra::{SVector, Vector6};
use ros_z::time::Time;
use types::localization::PoseEstimate;

use super::lie;
use crate::{
    Localization3dParameters,
    parameters::{AccelerometerParameters, ImuParameters, ModelParameters},
};

pub(super) const ROTATION: usize = 0;
pub(super) const VELOCITY: usize = 3;
pub(super) const POSITION: usize = 6;
pub(super) const GYRO_BIAS: usize = 9;
pub(super) const ACCEL_BIAS: usize = 12;
pub(super) const MOTION: usize = GYRO_BIAS;
pub(super) const INERTIAL: usize = ACCEL_BIAS + 3;
pub(super) const DIM: usize = 30;
pub(super) type Covariance = SMatrix<f64, DIM, DIM>;

/// The filter tracks motion in Local, two past poses and the planar transform to Field.
/// The covariance describes left errors (`true * estimate.inverse()`). IMU bias errors
/// are additive in Robot axes.
#[derive(Clone)]
pub struct State {
    /// Robot → Local pose (translation in metres), available even before we locate the field.
    pub(crate) robot_to_local: Isometry3<Robot, Local, f64>,
    /// Velocity of the robot origin in Local axes (m/s).
    pub(super) velocity: Vector3<Local, f64>,
    /// Gyro bias in Robot axes (rad/s). Subtract it before integrating.
    pub(super) gyroscope_bias: Vector3<Robot, f64>,
    /// Accelerometer bias left after calibration, in Robot axes (m/s²).
    pub(super) accelerometer_bias: Vector3<Robot, f64>,
    /// Tangent-space covariance in block order. Unused blocks are zero.
    pub(super) covariance: Covariance,
    /// Source time through which the filter has processed motion.
    pub(super) time: Time,
    pub(super) max_imu_gap: Duration,
    pub(super) model: ModelParameters,
    pub(super) imu: ImuParameters,
    pub(super) gyroscope_random_walk: f64,
    pub(super) accelerometer_random_walk: f64,
    pub(super) accelerometer: Option<AccelerometerParameters>,
    pub(super) accelerometer_process_noise_variance: f64,
}

impl State {
    pub fn new(
        time: Time,
        pose: Isometry3<Robot, Local, f64>,
        p: &Localization3dParameters,
    ) -> Self {
        let mut state = Self {
            robot_to_local: pose,
            velocity: Vector3::zeros(),
            gyroscope_bias: Vector3::zeros(),
            accelerometer_bias: Vector3::zeros(),
            covariance: Covariance::zeros(),
            time,
            max_imu_gap: p.timing.max_imu_gap,
            model: p.model.clone(),
            imu: p.imu.clone(),
            gyroscope_random_walk: p.imu_bias.gyroscope_random_walk,
            accelerometer_random_walk: p.imu_bias.accelerometer_random_walk,
            accelerometer: p.accelerometer.clone(),
            accelerometer_process_noise_variance: p.accelerometer_process_noise_variance,
        };
        for (offset, sigma) in [
            (ROTATION, 0.1),
            (POSITION, 0.1),
            (VELOCITY, p.initial_velocity_sigma),
            (GYRO_BIAS, p.imu_bias.gyroscope_initial_sigma),
            (ACCEL_BIAS, p.imu_bias.accelerometer_initial_sigma),
        ] {
            state
                .covariance
                .fixed_view_mut::<3, 3>(offset, offset)
                .fill_diagonal(sigma * sigma);
        }
        state.covariance[(POSITION + 2, POSITION + 2)] = p.initial_height_sigma.powi(2);
        // Changing the initial attitude should not change the position uncertainty.
        let arm = pose.inner.translation.vector.cross_matrix();
        let cross = arm * state.covariance.fixed_view::<3, 3>(ROTATION, ROTATION);
        state
            .covariance
            .fixed_view_mut::<3, 3>(POSITION, ROTATION)
            .copy_from(&cross);
        state
            .covariance
            .fixed_view_mut::<3, 3>(ROTATION, POSITION)
            .copy_from(&cross.transpose());
        state
            .covariance
            .fixed_view_mut::<3, 3>(POSITION, POSITION)
            .add_assign(cross * arm.transpose());
        state
    }

    /// Pose, velocity, biases and covariance all refer to this source time.
    pub fn time(&self) -> Time {
        self.time
    }

    fn local_pose_map() -> SMatrix<f64, 6, DIM> {
        let mut map = SMatrix::<f64, 6, DIM>::zeros();
        map.fixed_view_mut::<3, 3>(0, ROTATION).fill_with_identity();
        map.fixed_view_mut::<3, 3>(3, POSITION).fill_with_identity();
        map
    }

    pub fn local_estimate(&self) -> PoseEstimate<Robot, Local> {
        let pose = self.robot_to_local;
        let map = lie::adjoint(&pose.inner.inverse()) * Self::local_pose_map();
        PoseEstimate {
            pose,
            covariance: map * self.covariance * map.transpose(),
        }
    }

    /// Express the covariance in the tangent space of the updated estimate.
    #[cfg(test)]
    fn reset<const N: usize>(&mut self, offset: usize, jacobian: SMatrix<f64, N, N>) {
        let rows = jacobian * self.covariance.fixed_rows::<N>(offset);
        self.covariance.fixed_rows_mut::<N>(offset).copy_from(&rows);
        let cols = self.covariance.fixed_columns::<N>(offset) * jacobian.transpose();
        self.covariance
            .fixed_columns_mut::<N>(offset)
            .copy_from(&cols);
    }

    #[cfg(test)]
    pub(super) fn inject(&mut self, delta: &SVector<f64, DIM>) {
        let theta = delta.fixed_rows::<3>(ROTATION).into_owned();
        if delta.fixed_rows::<MOTION>(0).norm_squared() != 0.0 {
            let twist = |i| {
                Vector6::from_iterator(theta.iter().chain(delta.fixed_rows::<3>(i).iter()).copied())
            };
            let p = twist(POSITION);
            let v = twist(VELOCITY);
            let inc = lie::exp(&p);
            let velocity = inc.rotation * self.velocity.inner + lie::exp(&v).translation.vector;
            self.robot_to_local.inner = inc * self.robot_to_local.inner;
            self.velocity.inner = velocity;
            let jp = lie::right_jacobian(&-p);
            let jv = lie::right_jacobian(&-v);
            let mut reset = SMatrix::<f64, MOTION, MOTION>::zeros();
            reset.fixed_view_mut::<6, 6>(0, 0).copy_from(&jv);
            reset
                .fixed_view_mut::<3, 3>(6, 0)
                .copy_from(&jp.fixed_view::<3, 3>(3, 0));
            reset
                .fixed_view_mut::<3, 3>(6, 6)
                .copy_from(&jp.fixed_view::<3, 3>(3, 3));
            self.reset(0, reset);
        }
        self.gyroscope_bias.inner += delta.fixed_rows::<3>(GYRO_BIAS);
        self.accelerometer_bias.inner += delta.fixed_rows::<3>(ACCEL_BIAS);
    }
}
