use std::ops::AddAssign;

use crate::{alignment::valid_visual_frame, parameters::VisualParameters};
use coordinate_systems::{Field, Robot};
use linear_algebra::Isometry3 as Transform;
use nalgebra::{
    Cholesky, Const, Isometry3, Matrix2, Matrix2x3, Matrix3, Rotation2, SMatrix, Vector2, Vector3,
};
use types::visual_localization::{FieldMarkAssociation, VisualLocalizationFrame};

use super::state::*;
use super::{CHI_SQUARED_2D_99, Innovation};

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

    pub(super) fn correct_alignment(
        &mut self,
        measurement_jacobian: SMatrix<f64, 2, DIM>,
        residual: Vector2<f64>,
        planar_map: SMatrix<f64, 3, DIM>,
    ) -> Option<()> {
        let noise = Matrix2::identity() * self.visual_feature_noise_variance;
        let Innovation {
            cross: state_innovation_cross,
            covariance: innovation_covariance,
            factor,
        } = self.gated_innovation(measurement_jacobian, residual, noise, CHI_SQUARED_2D_99)?;
        let planar_innovation_cross = planar_map * state_innovation_cross;
        let gain = factor
            .solve(&planar_innovation_cross.transpose())
            .transpose();
        let step = gain * residual;
        if !step.iter().all(|x| x.is_finite()) {
            return None;
        }

        // Only the alignment rows have nonzero Kalman gain. The Joseph update changes their
        // cross-covariance with Local while leaving the Local covariance intact.
        let row_reduction = gain * state_innovation_cross.transpose();
        let alignment_reduction = row_reduction.fixed_columns::<3>(ALIGNMENT);
        let alignment_covariance = self.covariance.fixed_view::<3, 3>(ALIGNMENT, ALIGNMENT)
            - alignment_reduction
            - alignment_reduction.transpose()
            + gain * innovation_covariance * gain.transpose();
        self.covariance
            .fixed_rows_mut::<3>(ALIGNMENT)
            .add_assign(-row_reduction);
        let local_alignment_cross = self
            .covariance
            .fixed_view::<3, ALIGNMENT>(ALIGNMENT, 0)
            .transpose();
        self.covariance
            .fixed_view_mut::<ALIGNMENT, 3>(0, ALIGNMENT)
            .copy_from(&local_alignment_cross);
        self.covariance
            .fixed_view_mut::<3, 3>(ALIGNMENT, ALIGNMENT)
            .copy_from(&alignment_covariance.symmetric_part());
        self.inject_alignment(step);
        Some(())
    }

    /// Apply all marks to a copy so the caller can reject the whole exposure if any mark fails or
    /// the tracking state disallows the update.
    pub fn corrected_by_marks(
        &self,
        frame: &VisualLocalizationFrame,
        visual: &VisualParameters,
    ) -> Option<Self> {
        if !valid_visual_frame(frame, visual) {
            return None;
        }
        let camera = Projection::new(frame);
        let mut trial = self.clone();
        for mark in &frame.associations {
            let (pose, pose_map) = trial.field_pose_map()?;
            let (pose_jacobian, residual) = camera.mark_model(&pose, mark, visual)?;
            let planar_map = Self::planar_correction_map(&pose, &pose_map)?;
            trial.correct_alignment(pose_jacobian * pose_map, residual, planar_map)?;
        }
        Some(trial)
    }
}
