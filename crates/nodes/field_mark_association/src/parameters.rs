use std::time::Duration;

use ros_z::Message;
use serde::{Deserialize, Serialize};

use crate::global_association::GlobalAssociationConfig as GlobalLocalizerParameters;

#[derive(Clone, Debug, Deserialize, Serialize, Message)]
#[serde(deny_unknown_fields)]
pub struct FieldMarkAssociationParameters {
    /// Global geometry checks and the noise model and work limits shared with tracking.
    pub global_localizer: GlobalLocalizerParameters,
    pub tracking: TrackingAssociationParameters,
    /// Oldest detection the EKF will consider for matching.
    pub max_detection_age: Duration,
}

impl FieldMarkAssociationParameters {
    pub fn validate(&self) -> Result<(), String> {
        self.global_localizer.validate()?;
        self.tracking.validate()?;
        if self.max_detection_age.is_zero() {
            return Err("max_detection_age must be > 0".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Message)]
#[serde(deny_unknown_fields)]
pub struct TrackingAssociationParameters {
    /// Iteration limit for the covariance eigensolver. Zero would allow an unbounded solve.
    pub covariance_eigen_max_iterations: usize,
    /// Maximum error for a returned match (px). More distant matches can still rule it out.
    pub max_pixel_distance: f32,
    /// Count only detections with at least one gated candidate.
    /// For 1–5 gated features, the best joint Gaussian log likelihood must beat the runner-up by more
    /// than `ln(score_ratio)`. For larger sets, remove each winning match in turn. The drop in
    /// score must exceed `1 - 1/score_ratio` times that match's normalized Gaussian benefit.
    pub score_ratio: f32,
}

impl TrackingAssociationParameters {
    fn validate(&self) -> Result<(), String> {
        if self.covariance_eigen_max_iterations == 0
            || !self.max_pixel_distance.is_finite()
            || self.max_pixel_distance <= 0.0
            || !self.score_ratio.is_finite()
            || self.score_ratio <= 1.0
        {
            return Err(
                "invalid tracking eigensolver iteration limit, pixel distance or score ratio"
                    .into(),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{global_config, parameters};

    #[test]
    fn guided_consensus_and_height_limits_are_validated() {
        for fraction in [0.0, 1.0, 1.1, f32::NAN] {
            let config = GlobalLocalizerParameters {
                min_downward_ray_fraction: fraction,
                ..global_config()
            };
            assert!(
                config
                    .validate()
                    .unwrap_err()
                    .contains("min_downward_ray_fraction")
            );
        }
        let equilateral = 3.0_f32.sqrt() / 4.0;
        GlobalLocalizerParameters {
            min_seed_quality: equilateral.next_down(),
            ..global_config()
        }
        .validate()
        .unwrap();
        for quality in [0.0, equilateral, 0.45, 0.5, 0.6, f32::NAN] {
            let config = GlobalLocalizerParameters {
                min_seed_quality: quality,
                ..global_config()
            };
            assert!(config.validate().unwrap_err().contains("min_seed_quality"));
        }
        for fraction in [0.0, -0.1, 1.1, f32::NAN] {
            let config = GlobalLocalizerParameters {
                min_inlier_fraction: fraction,
                ..global_config()
            };
            assert!(config.validate().is_err());
        }
        for ratio in [1.0, f32::NAN, f32::INFINITY] {
            let config = GlobalLocalizerParameters {
                score_ratio: ratio,
                ..global_config()
            };
            assert!(config.validate().is_err());
        }
        let mut config = global_config();
        config.max_camera_height = config.min_camera_height;
        assert!(config.validate().is_err());
        config.max_camera_height = global_config().max_camera_height;
        config.class_mismatch_penalty = f32::NAN;
        assert!(config.validate().is_err());
    }

    #[test]
    fn validate_detection_limits_and_reject_unknown_settings() {
        assert!(serde_json::from_str::<FieldMarkAssociationParameters>("{}").is_err());
        let parameters = parameters();
        parameters.validate().unwrap();
        let serialized = serde_json::json!(&parameters);
        for setting in [
            "symmetry_epsilon",
            "min_pair_distance",
            "min_triangle_denominator",
        ] {
            assert!(serialized["global_localizer"].get(setting).is_none());
            let mut json = serialized.clone();
            json["global_localizer"][setting] = serde_json::json!(0.001);
            assert!(serde_json::from_value::<FieldMarkAssociationParameters>(json).is_err());
        }
        for setting in ["covariance_symmetry_tolerance", "covariance_psd_tolerance"] {
            assert!(serialized["tracking"].get(setting).is_none());
            let mut json = serialized.clone();
            json["tracking"][setting] = serde_json::json!(0.001);
            assert!(serde_json::from_value::<FieldMarkAssociationParameters>(json).is_err());
        }
        let mut config = parameters.global_localizer;
        config.seed_pool_size = 3;
        config.max_retained_detections = 3;
        config.min_inliers = 4;
        assert!(
            config
                .validate()
                .unwrap_err()
                .contains("max_retained_detections")
        );
        config.min_inliers = 3;
        config.validate().unwrap();
        config.max_retained_detections = 64;
        config.max_work = 2_000_000;
        config.validate().unwrap();
        config.min_inliers = 2;
        assert!(config.validate().is_err());
        config.min_inliers = 3;
        config.max_input_detections = 63;
        assert!(config.validate().is_err());
    }

    #[test]
    fn detection_age_limit_must_be_positive() {
        let mut config = parameters();
        config.validate().unwrap();
        config.max_detection_age = Duration::ZERO;
        assert!(config.validate().is_err());
    }
}
