use std::{ops::AddAssign, time::Duration};

use coordinate_systems::{Field, LeftCameraPixel, Local, Robot};
use linear_algebra::{Isometry2, Isometry3, Vector3};
use nalgebra::{Isometry3 as Pose, Matrix3, SMatrix, SVector, Vector2, Vector6};
use ros_z::time::Time;
use types::localization::PoseEstimate;

pub(crate) type RobotCamera = projection::CameraMatrix<Robot, LeftCameraPixel>;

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
pub(super) const ALIGNMENT: usize = CAMERA + 6;
pub(super) const MOTION: usize = GYRO_BIAS;
pub(super) const INERTIAL: usize = ACCEL_BIAS + 3;
pub(super) const DIM: usize = ALIGNMENT + 3;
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
    pub(super) camera: Option<(Time, RobotCamera, Isometry3<Robot, Local, f64>)>,
    /// Keep the latest visual odometry epoch even if the frame yielded no pose.
    pub(super) camera_epoch: u64,
    /// Yaw (rad) and translation (m) from Local to Field, once initialized.
    pub(crate) local_to_field: Option<Isometry2<Local, Field, f64>>,
    /// Calibration and noise settings stay fixed for the lifetime of the filter.
    pub(super) max_imu_gap: Duration,
    pub(super) model: ModelParameters,
    pub(super) imu: ImuParameters,
    pub(super) gyroscope_random_walk: f64,
    pub(super) accelerometer_random_walk: f64,
    pub(super) accelerometer: Option<AccelerometerParameters>,
    pub(super) accelerometer_process_noise_variance: f64,
    pub(super) kinematic_odometry_noise: Option<KinematicOdometryNoise>,
    pub(super) visual_feature_noise_variance: f64,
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
            local_to_field: None,
            max_imu_gap: p.timing.max_imu_gap,
            model: p.model.clone(),
            imu: p.imu.clone(),
            gyroscope_random_walk: p.imu_bias.gyroscope_random_walk,
            accelerometer_random_walk: p.imu_bias.accelerometer_random_walk,
            accelerometer: p.accelerometer.clone(),
            accelerometer_process_noise_variance: p.accelerometer_process_noise_variance,
            kinematic_odometry_noise: p.kinematic_odometry_noise.clone(),
            visual_feature_noise_variance: p.visual_feature_noise_variance,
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
    pub(crate) fn time(&self) -> Time {
        self.time
    }

    pub(super) fn local_pose_map() -> SMatrix<f64, 6, DIM> {
        let mut map = SMatrix::<f64, 6, DIM>::zeros();
        map.fixed_view_mut::<3, 3>(0, ROTATION).fill_with_identity();
        map.fixed_view_mut::<3, 3>(3, POSITION).fill_with_identity();
        map
    }

    pub(crate) fn field_pose(&self) -> Option<Isometry3<Robot, Field, f64>> {
        Some(self.local_to_field?.to_3d() * self.robot_to_local)
    }

    pub(super) fn field_pose_map(&self) -> Option<(Pose<f64>, SMatrix<f64, 6, DIM>)> {
        let a = self.local_to_field?.to_3d().inner;
        let pose = a * self.robot_to_local.inner;
        let mut map = lie::adjoint(&a) * Self::local_pose_map();
        for (i, row) in [2, 3, 4].into_iter().enumerate() {
            map[(row, ALIGNMENT + i)] = 1.0;
        }
        Some((pose, lie::adjoint(&pose.inverse()) * map))
    }

    /// Map a state error to a left correction of Local → Field that produces the same change in
    /// the robot's field position and heading.
    pub(super) fn planar_correction_map(
        pose: &Pose<f64>,
        map: &SMatrix<f64, 6, DIM>,
    ) -> Option<SMatrix<f64, 3, DIM>> {
        let rotation = pose.rotation.to_rotation_matrix().into_inner();
        // Differentiate the heading for a rotation in the robot's frame.
        let heading = heading_jacobian(rotation.column(0).into_owned(), 1e-12)? * rotation;
        let mut projection = SMatrix::<f64, 3, 6>::zeros();
        projection.fixed_view_mut::<1, 3>(0, 0).copy_from(&heading);
        // Offset the translation that a rotation about the field origin would introduce.
        projection
            .fixed_view_mut::<2, 3>(1, 0)
            .copy_from(&(Vector2::new(pose.translation.y, -pose.translation.x) * heading));
        projection
            .fixed_view_mut::<2, 3>(1, 3)
            .copy_from(&rotation.fixed_rows::<2>(0));
        Some(projection * map)
    }

    /// Robot → Field pose and right-local covariance, including correlations with alignment.
    pub fn field_estimate(&self) -> Option<PoseEstimate<Robot, Field>> {
        let (pose, map) = self.field_pose_map()?;
        Some(PoseEstimate {
            pose: Isometry3::wrap(pose),
            covariance: map * self.covariance * map.transpose(),
        })
    }

    pub(crate) fn local_estimate(&self) -> PoseEstimate<Robot, Local> {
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
        self.inject_alignment(delta.fixed_rows::<3>(ALIGNMENT).into_owned());
    }

    pub(super) fn shift_alignment(
        &mut self,
        delta: nalgebra::Vector3<f64>,
    ) -> Option<Vector6<f64>> {
        let alignment = self.local_to_field.as_mut()?;
        let step = Vector6::new(0., 0., delta.x, delta.y, delta.z, 0.);
        let pose = lie::exp(&step) * alignment.to_3d().inner;
        alignment.inner =
            nalgebra::Isometry2::new(pose.translation.vector.xy(), pose.rotation.euler_angles().2);
        Some(step)
    }

    pub(super) fn inject_alignment(&mut self, delta: nalgebra::Vector3<f64>) {
        if delta.norm_squared() != 0.0
            && let Some(step) = self.shift_alignment(delta)
        {
            let jac = lie::right_jacobian(&-step);
            let axes = [2, 3, 4];
            Self::reset(
                &mut self.covariance,
                ALIGNMENT,
                Matrix3::from_fn(|r, c| jac[(axes[r], axes[c])]),
            );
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
