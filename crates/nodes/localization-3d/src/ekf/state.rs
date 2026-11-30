use std::ops::AddAssign;

use coordinate_systems::{Local, Robot};
use linear_algebra::Isometry3;
use nalgebra::SMatrix;
use ros_z::time::Time;
use types::localization::PoseEstimate;

use super::lie;
use crate::Localization3dParameters;

pub(super) const ROTATION: usize = 0;
pub(super) const VELOCITY: usize = 3;
pub(super) const POSITION: usize = 6;
pub(super) const GYRO_BIAS: usize = 9;
pub(super) const ACCEL_BIAS: usize = 12;
pub(super) const DIM: usize = 30;
pub(super) type Covariance = SMatrix<f64, DIM, DIM>;

/// The filter tracks motion in Local, two past poses and the planar transform to Field.
/// The covariance describes left errors (`true * estimate.inverse()`). IMU bias errors
/// are additive in Robot axes.
#[derive(Clone)]
pub struct State {
    /// Robot → Local pose (translation in metres), available even before we locate the field.
    pub(crate) robot_to_local: Isometry3<Robot, Local, f64>,
    /// Tangent-space covariance in block order. Unused blocks are zero.
    pub(super) covariance: Covariance,
    /// Source time through which the filter has processed motion.
    pub(super) time: Time,
}

impl State {
    pub fn new(
        time: Time,
        pose: Isometry3<Robot, Local, f64>,
        p: &Localization3dParameters,
    ) -> Self {
        let mut state = Self {
            robot_to_local: pose,
            covariance: Covariance::zeros(),
            time,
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
}
