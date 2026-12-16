use std::time::Duration;

use linear_algebra::{IntoTransform, Vector3, point};
use nalgebra::{Isometry3, Vector2};
use projection::intrinsic::Intrinsic;
use types::visual_localization::{
    FieldMarkAssociation, VisualAssociationSource, VisualLocalizationFrame,
};

use crate::{
    AccelerometerParameters, ImuBiasParameters, ImuParameters, InputParameters,
    KinematicOdometryNoise, Localization3dParameters, ModelParameters, TimingParameters,
    VisualParameters,
};

pub(crate) fn parameters() -> Localization3dParameters {
    Localization3dParameters {
        timing: TimingParameters {
            announcement_lag: Duration::from_millis(40),
            max_imu_gap: Duration::from_millis(20),
            max_camera_gap: Duration::from_millis(20),
            startup_kinematics_freshness: Duration::from_millis(100),
        },
        model: ModelParameters {
            foot_sigma: 0.01,
            visual_odometry_sigma: 0.1,
            gravity: 9.81,
            alignment_translation_random_walk: 0.1,
            alignment_yaw_random_walk: 0.05,
        },
        diagnostic_interval: Duration::from_millis(25),
        visual: VisualParameters {
            min_associations: 3,
            max_associations: 32,
            min_reprojection_depth: 0.01,
            min_detection_separation_px: 1.0,
            min_landmark_separation_m: 1e-4,
            max_rms_px: 10.0,
            min_downward_ray: 1e-6,
        },
        inputs: InputParameters {
            imu_queue: 500,
            camera_cache: 1500,
            field_cache: 1,
        },
        imu: ImuParameters {
            gyroscope_noise_density: (2e-5_f64).sqrt(),
            integration_noise_density: 1e-4,
            tilt_sigma: 0.02,
            reference_duration: Duration::from_millis(100),
        },
        imu_bias: ImuBiasParameters {
            accelerometer_initial_sigma: 1.0,
            gyroscope_initial_sigma: 0.02,
            accelerometer_random_walk: 0.002,
            gyroscope_random_walk: 0.0002,
        },
        kinematic_odometry_noise: Some(KinematicOdometryNoise {
            position_sigma: Vector2::repeat(0.005),
            translation_variance_per_second: Vector2::repeat(0.001),
        }),
        accelerometer: None,
        initial_height_sigma: 1.0,
        initial_velocity_sigma: 5.0,
        recovery_height_gate: 9.0,
        max_tilt_error: 20.0_f64.to_radians(),
        accelerometer_process_noise_variance: 10.0,
        visual_feature_noise_variance: 100.0,
        max_heading_error: 20.0_f64.to_radians(),
        max_heading_reference_drift_per_second: 0.5_f64.to_radians(),
        tracking_timeout: Duration::from_secs(2),
        visual_tracking_timeout: Duration::from_secs(2),
    }
}

pub(crate) fn accelerometer() -> AccelerometerParameters {
    AccelerometerParameters {
        bias: Vector3::zeros(),
        scale: nalgebra::Vector3::repeat(1.0),
        position: Vector3::zeros(),
        noise_density: 0.3,
    }
}

pub(crate) fn image() -> VisualLocalizationFrame {
    VisualLocalizationFrame {
        epoch: 0,
        generation: 0,
        source: VisualAssociationSource::Global,
        robot_to_camera: Isometry3::rotation(nalgebra::Vector3::x() * std::f32::consts::PI)
            .framed_transform(),
        camera_intrinsic: Intrinsic::new(Vector2::repeat(400.), point![320., 240.]),
        associations: [(-0.5, -0.4), (0.5, -0.4), (0.5, 0.4), (-0.5, 0.4)]
            .map(|(x, y)| FieldMarkAssociation {
                detection: point![320. + 400. * x, 240. - 400. * y],
                field_point: point![x, y, 0.],
            })
            .to_vec(),
    }
}
