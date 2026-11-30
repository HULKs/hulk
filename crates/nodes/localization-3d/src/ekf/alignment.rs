use crate::{alignment::valid_visual_frame, parameters::VisualParameters};
use coordinate_systems::{Field, Robot};
use linear_algebra::Isometry3 as Transform;
use nalgebra::{
    Cholesky, Const, Isometry3, Matrix2x3, Matrix3, Rotation2, SMatrix, Vector2, Vector3,
};
use types::visual_localization::{FieldMarkAssociation, VisualLocalizationFrame};

use super::state::*;

struct AlignmentFit {
    normal_factor: Cholesky<f64, Const<3>>,
    local_coupling: SMatrix<f64, 3, DIM>,
}

pub(super) struct Projection {
    rotation: Matrix3<f64>,
    translation: Vector3<f64>,
    focals: Vector2<f64>,
    center: Vector2<f64>,
}

impl Projection {
    pub(super) fn new(frame: &VisualLocalizationFrame) -> Self {
        let camera = frame.robot_to_camera.inner.cast::<f64>();
        Self {
            rotation: camera.rotation.to_rotation_matrix().into_inner(),
            translation: camera.translation.vector,
            focals: frame.camera_intrinsic.focals.cast(),
            center: frame.camera_intrinsic.optical_center.inner.coords.cast(),
        }
    }

    pub(super) fn mark_model(
        &self,
        pose: &Isometry3<f64>,
        mark: &FieldMarkAssociation,
        visual: &VisualParameters,
    ) -> Option<(SMatrix<f64, 2, 6>, Vector2<f64>)> {
        let robot = pose.inverse_transform_point(&mark.field_point.inner.cast());
        let point = self.rotation * robot.coords + self.translation;
        if !point.iter().all(|v| v.is_finite()) || point.z <= visual.min_reprojection_depth {
            return None;
        }
        let normalized = point.xy() / point.z;
        let f = self.focals;
        let projection = Matrix2x3::new(f.x, 0., -f.x * normalized.x, 0., f.y, -f.y * normalized.y)
            / point.z
            * self.rotation;
        let mut j = SMatrix::<f64, 2, 6>::zeros();
        j.fixed_view_mut::<2, 3>(0, 0)
            .copy_from(&(projection * robot.coords.cross_matrix()));
        j.fixed_view_mut::<2, 3>(0, 3).copy_from(&-projection);
        Some((
            j,
            mark.detection.inner.coords.cast::<f64>() - f.component_mul(&normalized) - self.center,
        ))
    }
}

impl State {
    /// Initialize Local → Field from an independent field pose fit. Use the image normal
    /// equations to estimate the fit uncertainty and its correlation with Local.
    pub fn with_alignment(
        &self,
        field_pose: Transform<Robot, Field, f64>,
        frame: &VisualLocalizationFrame,
        visual: &VisualParameters,
    ) -> Option<Self> {
        if !valid_visual_frame(frame, visual) {
            return None;
        }
        self.with_validated_alignment_frame(field_pose, frame, visual)
    }

    pub(crate) fn with_validated_alignment_frame(
        &self,
        field_pose: Transform<Robot, Field, f64>,
        frame: &VisualLocalizationFrame,
        visual: &VisualParameters,
    ) -> Option<Self> {
        let field_pose = field_pose.inner;
        let local = self.robot_to_local.inner;
        let yaw = field_pose.rotation.euler_angles().2 - local.rotation.euler_angles().2;
        let xy = field_pose.translation.vector.xy()
            - Rotation2::new(yaw) * local.translation.vector.xy();
        let mut trial = self.clone();
        trial.local_to_field = Some(linear_algebra::Isometry2::wrap(nalgebra::Isometry2::new(
            xy, yaw,
        )));
        let fit = trial.fit_alignment(frame, visual)?;
        trial.initialize_alignment_covariance(fit);
        trial.finite().then_some(trial)
    }

    fn fit_alignment(
        &mut self,
        frame: &VisualLocalizationFrame,
        visual: &VisualParameters,
    ) -> Option<AlignmentFit> {
        const MAX_ITERATIONS: usize = 5;

        // The global fit also estimates height. Here we need the covariance of x, y and yaw at
        // the filter's current height and tilt, so hold both fixed.
        let camera = Projection::new(frame);
        for iteration in 1..=MAX_ITERATIONS {
            let (pose, pose_map) = self.field_pose_map()?;
            let mut normal = Matrix3::zeros();
            let mut local_coupling = SMatrix::<f64, 3, DIM>::zeros();
            let mut gradient = Vector3::zeros();
            let mut squared_error = 0.0;
            for mark in &frame.associations {
                let (pose_jacobian, residual) = camera.mark_model(&pose, mark, visual)?;
                if !residual.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let mut local_jacobian = pose_jacobian * pose_map;
                let alignment_jacobian = local_jacobian.fixed_columns::<3>(ALIGNMENT).into_owned();
                local_jacobian.fixed_columns_mut::<3>(ALIGNMENT).fill(0.);
                normal += alignment_jacobian.transpose() * alignment_jacobian;
                local_coupling += alignment_jacobian.transpose() * local_jacobian;
                gradient += alignment_jacobian.transpose() * residual;
                squared_error += residual.norm_squared();
            }

            let normal_factor = normal.cholesky()?;
            let step = normal_factor.solve(&gradient);
            if !step.iter().all(|v| v.is_finite()) {
                return None;
            }
            if iteration < MAX_ITERATIONS && step.norm_squared() > 1e-12 {
                self.shift_alignment(step)?;
                continue;
            }
            if squared_error > frame.associations.len() as f64 * visual.max_rms_px.powi(2) {
                return None;
            }
            return Some(AlignmentFit {
                normal_factor,
                local_coupling,
            });
        }
        None
    }

    fn initialize_alignment_covariance(&mut self, fit: AlignmentFit) {
        let fit_jacobian = -fit.normal_factor.solve(&fit.local_coupling);
        let cross_covariance = fit_jacobian * self.covariance;
        let alignment_covariance = cross_covariance * fit_jacobian.transpose()
            + fit.normal_factor.inverse() * self.visual_feature_noise_variance;
        self.covariance
            .fixed_rows_mut::<3>(ALIGNMENT)
            .copy_from(&cross_covariance);
        self.covariance
            .fixed_columns_mut::<3>(ALIGNMENT)
            .copy_from(&cross_covariance.transpose());
        self.covariance
            .fixed_view_mut::<3, 3>(ALIGNMENT, ALIGNMENT)
            .copy_from(&alignment_covariance);
    }
}
