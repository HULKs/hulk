use nalgebra::{Cholesky, Const, SMatrix, SVector};

pub mod lie;
mod odometry;
mod prediction;
mod state;
#[cfg(test)]
mod tests;

pub use state::State;
use state::*;

// Chi-squared gates for squared normalized innovations: residual dimension and quantile.
const CHI_SQUARED_1D_999: f64 = 10.83;
const CHI_SQUARED_2D_99: f64 = 9.21;
const CHI_SQUARED_3D_999: f64 = 16.3;
const CHI_SQUARED_6D_99: f64 = 16.81;

struct Innovation<const M: usize> {
    cross: SMatrix<f64, DIM, M>,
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
        Some(Innovation { cross, factor })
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
}
