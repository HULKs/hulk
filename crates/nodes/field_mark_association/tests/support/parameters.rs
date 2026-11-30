use std::time::Duration;

use super::{
    FieldMarkAssociationParameters, GlobalLocalizerParameters, TrackingAssociationParameters,
};

pub(super) fn parameters() -> FieldMarkAssociationParameters {
    FieldMarkAssociationParameters {
        global_localizer: global_config(),
        tracking: TrackingAssociationParameters {
            covariance_eigen_max_iterations: 64,
            max_pixel_distance: 80.0,
            score_ratio: 1.05,
        },
        max_detection_age: Duration::from_millis(250),
    }
}

pub(super) fn global_config() -> GlobalLocalizerParameters {
    GlobalLocalizerParameters {
        max_input_detections: 128,
        max_retained_detections: 32,
        seed_pool_size: 8,
        min_inliers: 3,
        confidence_threshold: 0.35,
        duplicate_pixel_distance: 1.0,
        min_detection_baseline: 0.25,
        min_downward_ray_fraction: 1.0e-4,
        min_seed_quality: 1.0e-5,
        detection_pixel_sigma: 2.0,
        imu_tilt_sigma: 0.02,
        height_sigma: 0.02,
        mahalanobis_gate: 9.21,
        min_inlier_fraction: 0.7,
        class_mismatch_penalty: 4.0,
        score_ratio: 1.05,
        min_camera_height: 0.25,
        max_camera_height: 2.0,
        max_rms_px: 10.0,
        min_reprojection_depth: 0.01,
        max_work: 100_000,
    }
}
