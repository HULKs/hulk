use std::{ops::AddAssign, time::Duration};

use coordinate_systems::{Local, Robot};
use linear_algebra::{Isometry3, Vector3};
use nalgebra::{SMatrix, SVector, Vector6};
use ros_z::time::Time;
use types::{camera_geometry::CameraGeometry, localization::PoseEstimate};

use super::lie;
use crate::{
    Localization3dParameters,
    parameters::{AccelerometerParameters, ImuParameters, KinematicOdometryNoise, ModelParameters},
};

pub(super) const ROTATION: usize = 0;
pub(super) const VELOCITY: usize = 3;
pub(super) const POSITION: usize = 6;
pub(super) const GYRO_BIAS: usize = 9;
pub(super) const ACCEL_BIAS: usize = 12;
pub(super) const LEG: usize = INERTIAL;
pub(super) const CAMERA: usize = LEG + 6;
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
    /// Time and Robot → Local pose at the end of the last leg odometry interval.
    pub(super) leg: Option<(Time, Isometry3<Robot, Local, f64>)>,
    /// Exposure time, geometry and Robot → Local pose at the last valid visual odometry endpoint.
    pub(super) camera: Option<(Time, CameraGeometry, Isometry3<Robot, Local, f64>)>,
    /// Keep the latest visual odometry epoch even if the frame yielded no pose.
    pub(super) camera_epoch: u64,

    pub(super) max_imu_gap: Duration,
    pub(super) model: ModelParameters,
    pub(super) imu: ImuParameters,
    pub(super) gyroscope_random_walk: f64,
    pub(super) accelerometer_random_walk: f64,
    pub(super) accelerometer: Option<AccelerometerParameters>,
    pub(super) accelerometer_process_noise_variance: f64,
    pub(super) kinematic_odometry_noise: Option<KinematicOdometryNoise>,
}

/// Derivative of atan2(y, x) under a left rotation. A vertical forward axis has no heading.
pub(super) fn heading_jacobian(
    forward: nalgebra::Vector3<f64>,
    min_horizontal_squared: f64,
) -> Option<nalgebra::RowVector3<f64>> {
    let horizontal = forward.xy().norm_squared();
    if horizontal < min_horizontal_squared {
        return None;
    }
    Some(nalgebra::RowVector3::new(
        -forward.x * forward.z / horizontal,
        -forward.y * forward.z / horizontal,
        1.0,
    ))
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
            leg: None,
            camera: None,
            camera_epoch: 0,
            max_imu_gap: p.timing.max_imu_gap,
            model: p.model.clone(),
            imu: p.imu.clone(),
            gyroscope_random_walk: p.imu_bias.gyroscope_random_walk,
            accelerometer_random_walk: p.imu_bias.accelerometer_random_walk,
            accelerometer: p.accelerometer.clone(),
            accelerometer_process_noise_variance: p.accelerometer_process_noise_variance,
            kinematic_odometry_noise: p.kinematic_odometry_noise.clone(),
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

    pub(super) fn local_pose_map() -> SMatrix<f64, 6, DIM> {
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
    fn reset<const N: usize>(
        covariance: &mut Covariance,
        offset: usize,
        jacobian: SMatrix<f64, N, N>,
    ) {
        let rows = jacobian * covariance.fixed_rows::<N>(offset);
        covariance.fixed_rows_mut::<N>(offset).copy_from(&rows);
        let cols = covariance.fixed_columns::<N>(offset) * jacobian.transpose();
        covariance.fixed_columns_mut::<N>(offset).copy_from(&cols);
    }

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
            Self::reset(&mut self.covariance, 0, reset);
        }
        self.gyroscope_bias.inner += delta.fixed_rows::<3>(GYRO_BIAS);
        self.accelerometer_bias.inner += delta.fixed_rows::<3>(ACCEL_BIAS);
        for (offset, pose) in [
            (LEG, self.leg.as_mut().map(|(.., pose)| pose)),
            (CAMERA, self.camera.as_mut().map(|(.., pose)| pose)),
        ] {
            let Some(pose) = pose else { continue };
            let step = delta.fixed_rows::<6>(offset).into_owned();
            if step.norm_squared() != 0.0 {
                pose.inner = lie::exp(&step) * pose.inner;
                Self::reset(&mut self.covariance, offset, lie::right_jacobian(&-step));
            }
        }
    }

    pub(super) fn clone_pose_covariance(&mut self, offset: usize) {
        // Copy rows before columns so the column copy also fills the clone's own covariance.
        for (source, target) in [(ROTATION, offset), (POSITION, offset + 3)] {
            let rows = self.covariance.fixed_rows::<3>(source).into_owned();
            self.covariance.fixed_rows_mut::<3>(target).copy_from(&rows);
        }
        for (source, target) in [(ROTATION, offset), (POSITION, offset + 3)] {
            let columns = self.covariance.fixed_columns::<3>(source).into_owned();
            self.covariance
                .fixed_columns_mut::<3>(target)
                .copy_from(&columns);
        }
    }
}
