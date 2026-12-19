use nalgebra::{Cholesky, Const, SMatrix, SVector};

mod alignment;
mod lie;
mod odometry;
mod prediction;
mod state;
#[cfg(test)]
mod tests;

use crate::ImuBiasEstimate;
pub(crate) use state::RobotCamera;
pub use state::State;
use state::*;

// Chi-squared gates for squared normalized innovations: residual dimension and quantile.
const CHI_SQUARED_1D_999: f64 = 10.83;
const CHI_SQUARED_2D_99: f64 = 9.21;
const CHI_SQUARED_3D_999: f64 = 16.3;
const CHI_SQUARED_6D_99: f64 = 16.81;

struct Innovation<const M: usize> {
    cross: SMatrix<f64, DIM, M>,
    covariance: SMatrix<f64, M, M>,
    factor: Cholesky<f64, Const<M>>,
}

impl State {
    fn gated_innovation<const M: usize>(
        &self,
        h: SMatrix<f64, M, DIM>,
        residual: SVector<f64, M>,
        noise: SMatrix<f64, M, M>,
        gate: f64,
    ) -> Option<Innovation<M>> {
        let cross = self.covariance * h.transpose();
        let covariance = h * cross + noise;
        let factor = covariance.cholesky()?;
        if !residual.iter().all(|v| v.is_finite()) || residual.dot(&factor.solve(&residual)) > gate
        {
            return None;
        }
        Some(Innovation {
            cross,
            covariance,
            factor,
        })
    }

    fn correct<const M: usize>(
        &mut self,
        h: SMatrix<f64, M, DIM>,
        residual: SVector<f64, M>,
        noise: SMatrix<f64, M, M>,
        gate: f64,
    ) {
        let Some(Innovation { cross, factor, .. }) =
            self.gated_innovation(h, residual, noise, gate)
        else {
            return;
        };
        let gain = factor.solve(&cross.transpose()).transpose();
        let step = gain * residual;
        if !step.iter().all(|x| x.is_finite()) {
            return;
        }
        self.covariance = (self.covariance - gain * cross.transpose()).symmetric_part();
        self.inject(&step);
    }

    pub(crate) const DIMENSION: usize = DIM;

    pub(crate) fn finite(&self) -> bool {
        let finite_pose = |pose: &nalgebra::Isometry3<f64>| {
            pose.rotation
                .coords
                .iter()
                .chain(pose.translation.vector.iter())
                .all(|x| x.is_finite())
        };
        finite_pose(&self.robot_to_local.inner)
            && self
                .leg
                .as_ref()
                .is_none_or(|(.., pose)| finite_pose(&pose.inner))
            && self
                .camera
                .as_ref()
                .is_none_or(|(.., pose)| finite_pose(&pose.inner))
            && self
                .local_to_field
                .is_none_or(|a| a.inner.to_homogeneous().iter().all(|x| x.is_finite()))
            && self
                .velocity
                .inner
                .iter()
                .chain(self.gyroscope_bias.inner.iter())
                .chain(self.accelerometer_bias.inner.iter())
                .chain(self.covariance.iter())
                .all(|x| x.is_finite())
    }

    pub(crate) fn bias(&self) -> ImuBiasEstimate {
        ImuBiasEstimate {
            gyroscope: self.gyroscope_bias,
            accelerometer: self.accelerometer_bias,
            covariance: std::array::from_fn(|r| {
                std::array::from_fn(|c| self.covariance[(GYRO_BIAS + r, GYRO_BIAS + c)])
            }),
        }
    }
}
