use nalgebra::{
    Isometry3, Matrix1, Matrix2, Matrix3, Matrix6, Rotation2, SMatrix, Vector2, Vector3, Vector6,
    vector,
};
use types::{
    camera_geometry::CameraGeometry, odometry::KinematicOdometryDelta,
    visual_odometry::VisualOdometer,
};

use super::{
    CHI_SQUARED_1D_999, CHI_SQUARED_2D_99, CHI_SQUARED_3D_999, CHI_SQUARED_6D_99, lie, state::*,
};
use crate::parameters::KinematicOdometryNoise;

impl State {
    pub(crate) fn observe_up(&mut self, up: Vector3<f64>, dt: f64) {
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
    pub(crate) fn observe_feet(&mut self, feet: [Vector3<f64>; 2], supported: bool) {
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

    pub(super) fn leg_model(
        &self,
        measured: Vector2<f64>,
    ) -> Option<(SMatrix<f64, 2, DIM>, Vector2<f64>)> {
        let (_, previous) = self.leg?;
        let current = self.robot_to_local.inner.translation.vector;
        let previous = previous.inner;
        let forward = previous.rotation * Vector3::x();
        let yaw_j = heading_jacobian(forward, 1e-6)?;
        let yaw = Rotation2::new(-forward.y.atan2(forward.x));
        let d = current - previous.translation.vector;
        let predicted = yaw * d.xy();
        let mut h = SMatrix::<f64, 2, DIM>::zeros();
        let xy = yaw.matrix();
        h.fixed_view_mut::<2, 3>(0, ROTATION)
            .copy_from(&(-xy * current.cross_matrix().fixed_rows::<2>(0)));
        h.fixed_view_mut::<2, 2>(0, POSITION).copy_from(xy);
        h.fixed_view_mut::<2, 3>(0, LEG).copy_from(
            &(xy * previous
                .translation
                .vector
                .cross_matrix()
                .fixed_rows::<2>(0)
                - Vector2::new(-predicted.y, predicted.x) * yaw_j),
        );
        h.fixed_view_mut::<2, 2>(0, LEG + 3).copy_from(&-xy);
        Some((h, measured - predicted))
    }

    pub(crate) fn kinematic_noise_for(
        &self,
        sample: &KinematicOdometryDelta,
    ) -> Option<&KinematicOdometryNoise> {
        if sample.time != self.time || sample.previous_time >= self.time {
            return None;
        }
        self.kinematic_odometry_noise.as_ref()
    }

    pub(crate) fn observe_kinematic_odometry(&mut self, sample: KinematicOdometryDelta) {
        let Some(p) = self.kinematic_noise_for(&sample) else {
            return;
        };
        if self
            .leg
            .is_some_and(|(time, _)| time == sample.previous_time)
        {
            let variance = p.position_sigma.map(|s| s * s)
                + p.translation_variance_per_second
                    * self.time.abs_diff(sample.previous_time).as_secs_f64();
            let measured = sample.current_to_previous.inner.translation.vector.cast();
            if let Some((h, residual)) = self.leg_model(measured) {
                self.correct(
                    h,
                    residual,
                    Matrix2::from_diagonal(&variance),
                    CHI_SQUARED_2D_99,
                );
            }
        }
        self.clone_pose_covariance(LEG);
        self.leg = Some((self.time, self.robot_to_local));
    }

    pub(super) fn camera_model(
        &self,
        measured: Isometry3<f64>,
    ) -> Option<(SMatrix<f64, 6, DIM>, Vector6<f64>)> {
        let (_, _, previous) = self.camera?;
        let inverse = self.robot_to_local.inner.inverse();
        let error = inverse * previous.inner * measured;
        let angle = error.rotation.scaled_axis();
        if std::f64::consts::PI - angle.norm() < 1e-8 {
            return None;
        }
        let mut j = Matrix6::identity();
        j.fixed_view_mut::<3, 3>(0, 0)
            .copy_from(&lie::rotation_right_jacobian_inverse(-angle));
        j.fixed_view_mut::<3, 3>(3, 0)
            .copy_from(&-error.translation.vector.cross_matrix());
        let j = j * lie::adjoint(&inverse);
        let mut h = j * Self::local_pose_map();
        h.fixed_view_mut::<6, 6>(0, CAMERA).copy_from(&-j);
        let residual =
            Vector6::from_iterator(angle.iter().chain(error.translation.vector.iter()).copied());
        Some((h, residual))
    }

    fn visual_odometry_model(
        &self,
        sample: &VisualOdometer,
        camera: &CameraGeometry,
    ) -> Option<(SMatrix<f64, 6, DIM>, Vector6<f64>)> {
        let (previous_time, previous, _) = self.camera.as_ref()?;
        let delta = sample.delta.as_ref()?;
        if *previous_time != delta.previous_time
            || self.camera_epoch != sample.epoch
            || *previous_time >= self.time
        {
            return None;
        }
        let measured = previous.robot_to_camera.inner.cast::<f64>().inverse()
            * delta
                .current_left_camera_to_previous_left_camera
                .cast::<f64>()
            * camera.robot_to_camera.inner.cast::<f64>();
        self.camera_model(measured)
    }

    pub(crate) fn observe_visual_odometry(
        &mut self,
        sample: VisualOdometer,
        camera: Option<CameraGeometry>,
    ) {
        if sample.time != self.time || self.camera_epoch > sample.epoch {
            return;
        }
        if let Some(camera) = &camera
            && let Some((h, residual)) = self.visual_odometry_model(&sample, camera)
        {
            let noise = Matrix6::identity() * self.model.visual_odometry_sigma.powi(2);
            self.correct(h, residual, noise, CHI_SQUARED_6D_99);
        }
        if camera.is_some() {
            self.clone_pose_covariance(CAMERA);
        } else {
            self.covariance.fixed_rows_mut::<6>(CAMERA).fill(0.);
            self.covariance.fixed_columns_mut::<6>(CAMERA).fill(0.);
        }
        self.camera = camera.map(|geometry| (self.time, geometry, self.robot_to_local));
        self.camera_epoch = sample.epoch;
    }
}
