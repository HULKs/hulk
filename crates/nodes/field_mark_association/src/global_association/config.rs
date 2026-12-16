use crate::map::LANDMARK_COUNT;
use ros_z::Message;
use serde::{Deserialize, Serialize};

/// Settings for gravity-constrained global matching. Tracking shares the measurement noise model.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, Message)]
#[serde(deny_unknown_fields)]
pub struct GlobalAssociationConfig {
    /// Reject frames with more than this many supported detections before filtering.
    pub max_input_detections: usize,
    /// Limit on detections after filtering and removing duplicates.
    pub max_retained_detections: usize,
    /// How many top-ranked inliers to check for a non-collinear set.
    pub seed_pool_size: usize,
    pub min_inliers: usize,
    pub confidence_threshold: f32,
    /// Treat detections of the same class within this pixel distance as duplicates.
    pub duplicate_pixel_distance: f32,
    /// Minimum distance between the two marks that seed a pose (m).
    pub min_detection_baseline: f32,
    /// Minimum downward component of a unit camera ray for global matching.
    pub min_downward_ray_fraction: f32,
    /// Minimum normalized quality of a triangle used to seed a pose.
    pub min_seed_quality: f32,
    /// Minimum pixel uncertainty from detection and calibration, also used during tracking.
    pub detection_pixel_sigma: f32,
    /// Roll and pitch uncertainty shared by all marks in the frame (rad).
    pub imu_tilt_sigma: f32,
    /// Minimum camera height uncertainty during tracking (m). At startup the matcher estimates
    /// height from the marks instead.
    pub height_sigma: f32,
    /// Squared Mahalanobis distance limit for a 2D tracking residual. Global matching uses its
    /// square root. Joint tracking adjusts the limit to keep the same chi-square tail
    /// probability. Passing this check does not establish a unique assignment.
    pub mahalanobis_gate: f32,
    /// Fraction of distinct, confidence-filtered detections that must support the winning pose.
    /// Count detections even if their rays were too uncertain to use.
    pub min_inlier_fraction: f32,
    /// For an L/T/X mismatch, add this to the squared Mahalanobis distance of the pixel residual.
    /// Goalposts and penalty spots must match their class.
    pub class_mismatch_penalty: f32,
    /// Required score ratio between competing poses. Also controls how clearly the best
    /// assignment must win at a fixed pose.
    pub score_ratio: f32,
    /// Minimum height of the camera's optical centre above the field (m).
    pub min_camera_height: f32,
    pub max_camera_height: f32,
    /// Maximum unweighted RMS reprojection error of the fitted inliers (px).
    pub max_rms_px: f32,
    /// Minimum depth along the camera axis when checking a global fit.
    pub min_reprojection_depth: f32,
    /// Reject the frame if a call exceeds this budget. Global matching counts proposals, landmark
    /// projections, full map scans per assignment row, observations during refinement and checks
    /// for alternative assignments. It samples at most 128 hypotheses and 2048 proposals, so it
    /// can miss alternatives. Joint tracking counts each attempt to extend an assignment.
    /// Optional pairwise diagnostics are skipped if too little budget remains after certification.
    pub max_work: usize,
}

impl GlobalAssociationConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(3..=LANDMARK_COUNT).contains(&self.min_inliers) {
            return Err("global_localizer.min_inliers must be between 3 and the map size".into());
        }
        if self.min_inliers > self.max_retained_detections {
            return Err(
                "global_localizer.min_inliers must not exceed max_retained_detections".into(),
            );
        }
        if !(self.min_downward_ray_fraction > 0.0 && self.min_downward_ray_fraction < 1.0) {
            return Err("global_localizer.min_downward_ray_fraction must be in (0, 1)".into());
        }
        // Symmetric quality peaks at an equilateral triangle and must exceed the threshold.
        if !(self.min_seed_quality > 0.0 && self.min_seed_quality < 3.0_f32.sqrt() / 4.0) {
            return Err("global_localizer.min_seed_quality must be in (0, sqrt(3)/4)".into());
        }
        if !(0.0..=1.0).contains(&self.confidence_threshold) {
            return Err("global_localizer.confidence_threshold must be in [0, 1]".into());
        }
        if self.seed_pool_size < 3
            || self.seed_pool_size > self.max_retained_detections
            || self.max_input_detections < self.max_retained_detections
        {
            return Err("invalid global detection limits".into());
        }
        for (name, value) in [
            ("min_detection_baseline", self.min_detection_baseline),
            ("duplicate_pixel_distance", self.duplicate_pixel_distance),
            ("detection_pixel_sigma", self.detection_pixel_sigma),
            ("imu_tilt_sigma", self.imu_tilt_sigma),
            ("height_sigma", self.height_sigma),
            ("mahalanobis_gate", self.mahalanobis_gate),
            ("class_mismatch_penalty", self.class_mismatch_penalty),
            ("min_camera_height", self.min_camera_height),
            ("max_camera_height", self.max_camera_height),
            ("max_rms_px", self.max_rms_px),
            ("min_reprojection_depth", self.min_reprojection_depth),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(format!("global_localizer.{name} must be finite and > 0"));
            }
        }
        if !(self.min_inlier_fraction > 0.0 && self.min_inlier_fraction <= 1.0)
            || !self.score_ratio.is_finite()
            || self.score_ratio <= 1.0
            || self.min_camera_height >= self.max_camera_height
        {
            return Err("invalid global consensus, score ratio or camera height limits".into());
        }
        if self.max_work == 0 {
            return Err("global_localizer.max_work must be > 0".into());
        }
        Ok(())
    }
}
