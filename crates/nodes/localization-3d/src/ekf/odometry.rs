use nalgebra::{Matrix1, Matrix3, SMatrix, Vector3, vector};

use super::{CHI_SQUARED_1D_999, CHI_SQUARED_3D_999, state::*};

impl State {
    pub fn observe_up(&mut self, up: Vector3<f64>, dt: f64) {
        let inverse = self
            .robot_to_local
            .inner
            .rotation
            .inverse()
            .to_rotation_matrix();
        let mut h = SMatrix::<f64, 3, DIM>::zeros();
        h.fixed_view_mut::<3, 3>(0, ROTATION)
            .copy_from(&(inverse.matrix() * Vector3::z().cross_matrix()));
        let p = &self.imu;
        self.correct(
            h,
            up - inverse * Vector3::z(),
            Matrix3::identity() * (p.tilt_sigma.powi(2) * p.reference_duration.as_secs_f64() / dt),
            CHI_SQUARED_3D_999,
        );
    }

    /// A kinematic delta confirms continuous support. Use the lower sole to correct height in
    /// either direction at the end of that interval. Otherwise the robot may be airborne, so only
    /// correct ground penetration.
    pub fn observe_feet(&mut self, feet: [Vector3<f64>; 2], supported: bool) {
        if supported {
            let pose = self.robot_to_local.inner;
            let [left, right] = feet.map(|foot| pose.rotation * foot + pose.translation.vector);
            let contact = if left.z < right.z { left } else { right };
            self.correct_foot_height(contact, CHI_SQUARED_1D_999);
        } else {
            for foot in feet {
                let pose = self.robot_to_local.inner;
                let point = pose.rotation * foot + pose.translation.vector;
                if point.z < 0.0 {
                    self.correct_foot_height(point, f64::INFINITY);
                }
            }
        }
    }

    fn correct_foot_height(&mut self, point: Vector3<f64>, gate: f64) {
        let mut h = SMatrix::<f64, 1, DIM>::zeros();
        h.fixed_view_mut::<1, 3>(0, ROTATION)
            .copy_from(&(-point.cross_matrix().row(2)));
        h[(0, POSITION + 2)] = 1.0;
        self.correct(
            h,
            vector![-point.z],
            Matrix1::new(self.model.foot_sigma.powi(2)),
            gate,
        );
    }
}
