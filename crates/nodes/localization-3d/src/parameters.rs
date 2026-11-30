use std::time::Duration;

use coordinate_systems::Robot;
use linear_algebra::Vector3;
use nalgebra::Vector2;
use ros_z::Message;
use serde::{Deserialize, Serialize};

/// Timing and interpolation settings (seconds and nanoseconds). Restart to apply changes.
#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TimingParameters {
    /// How long to wait for source time announcements, including camera exposures.
    pub announcement_lag: Duration,
    pub max_imu_gap: Duration,
    pub max_camera_gap: Duration,
    pub startup_kinematics_freshness: Duration,
}

/// Restart the node to apply changes to the motion and observation models.
#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelParameters {
    /// Standard deviation of the measured sole height (m).
    pub foot_sigma: f64,
    /// Standard deviation of visual odometry translation (m) and rotation (rad).
    pub visual_odometry_sigma: f64,
    /// Gravitational acceleration (m/s²).
    pub gravity: f64,
    /// Planar drift in Local → Field that accounts for odometry error (m/√s).
    pub alignment_translation_random_walk: f64,
    /// Heading drift about the robot origin (rad/√s).
    pub alignment_yaw_random_walk: f64,
}

/// Visual checks for tracking, alignment and recovery. Changes take effect immediately.
#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VisualParameters {
    pub min_associations: usize,
    pub max_associations: usize,
    /// Minimum depth in front of the camera for reprojection (m).
    pub min_reprojection_depth: f64,
    pub min_detection_separation_px: f32,
    pub min_landmark_separation_m: f32,
    pub max_rms_px: f64,
    /// A rotated camera ray must point down by at least this much to seed a ground point.
    pub min_downward_ray: f64,
}

/// Queue and cache sizes in messages. Changes require a restart.
#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InputParameters {
    /// Capacity in batches, not individual IMU samples.
    pub imu_queue: usize,
    pub camera_cache: usize,
    pub field_cache: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ImuParameters {
    /// Gyro noise density ((rad/s)·√s).
    pub gyroscope_noise_density: f64,
    /// Noise density for position errors from integration and model mismatch (m/√s).
    pub integration_noise_density: f64,
    /// Standard deviation of the SDK's up direction over `reference_duration`.
    pub tilt_sigma: f64,
    /// Time span for `tilt_sigma`. Splitting it into more samples must not add weight.
    pub reference_duration: Duration,
}

#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ImuBiasParameters {
    pub accelerometer_initial_sigma: f64,
    pub gyroscope_initial_sigma: f64,
    /// Standard deviation of the bias random walk per √s.
    pub accelerometer_random_walk: f64,
    pub gyroscope_random_walk: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AccelerometerParameters {
    /// Specify bias in Robot axes (m/s²), the same frame the SDK uses for specific force.
    pub bias: Vector3<Robot, f64>,
    /// Scale each axis after subtracting its bias.
    pub scale: nalgebra::Vector3<f64>,
    /// Offset from the robot origin to the IMU in Robot axes (m).
    pub position: Vector3<Robot, f64>,
    /// White noise density for specific force, including model error ((m/s²)·√s).
    pub noise_density: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KinematicOdometryNoise {
    /// Minimum standard deviation per odometry delta, forward then lateral (m).
    pub position_sigma: Vector2<f64>,
    /// Variance added per second, forward then lateral (m²/s).
    pub translation_variance_per_second: Vector2<f64>,
}

/// Runtime parameters for the 3D localization node.
///
/// `recovery_height_gate` compares the visual seed with the local estimate only at startup.
/// `accelerometer_process_noise_variance` applies only when `accelerometer` is absent.
#[derive(Clone, Debug, Deserialize, Serialize, Message, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Localization3dParameters {
    pub timing: TimingParameters,
    pub model: ModelParameters,
    pub diagnostic_interval: Duration,
    pub visual: VisualParameters,
    pub inputs: InputParameters,
    pub kinematic_odometry_noise: Option<KinematicOdometryNoise>,
    pub accelerometer: Option<AccelerometerParameters>,
    pub imu_bias: ImuBiasParameters,
    pub imu: ImuParameters,
    /// Use broad priors for initial height and velocity. Neither standing height nor zero
    /// velocity is a measurement.
    pub initial_height_sigma: f64,
    pub initial_velocity_sigma: f64,
    /// Maximum squared normalized difference between the current and proposed heights.
    pub recovery_height_gate: f64,
    /// Largest allowed angle between the estimated and measured up directions (rad).
    pub max_tilt_error: f64,
    /// Spectral density of the white acceleration noise driving translation.
    pub accelerometer_process_noise_variance: f64,
    /// Measurement variance for each accepted image match (px²).
    pub visual_feature_noise_variance: f64,
    /// Maximum visual heading error relative to propagated IMU heading (rad, below π/2).
    pub max_heading_error: f64,
    /// How fast visual tracking may adjust the IMU heading reference in Field (rad/s).
    pub max_heading_reference_drift_per_second: f64,
    /// Declare localization lost if the filter produces no new estimate within this interval.
    /// Requires restart because the collector reads this at startup.
    /// Measured from the latest IMU timestamp. The collector also reconnects after
    /// this long without a nonempty batch.
    /// Both tracking timeouts must exceed `timing.announcement_lag`.
    pub tracking_timeout: Duration,
    /// Tracking timeout since the last newly acknowledged valid reprojection.
    pub visual_tracking_timeout: Duration,
}

impl Localization3dParameters {
    /// Allow live changes to the diagnostic rate, measurement checks and tracking thresholds.
    pub(crate) fn validate_update(&self, candidate: &Self) -> Result<(), String> {
        candidate.validate()?;

        // Match exhaustively so every new field needs an explicit live/restart decision.
        let Self {
            diagnostic_interval: _,
            visual: _,
            recovery_height_gate: _,
            max_tilt_error: _,
            max_heading_error: _,
            max_heading_reference_drift_per_second: _,
            visual_tracking_timeout: _,
            timing,
            tracking_timeout,
            model,
            inputs,
            kinematic_odometry_noise,
            accelerometer,
            imu_bias,
            imu,
            initial_height_sigma,
            initial_velocity_sigma,
            accelerometer_process_noise_variance,
            visual_feature_noise_variance,
        } = candidate;

        if *timing != self.timing
            || *tracking_timeout != self.tracking_timeout
            || *model != self.model
            || *inputs != self.inputs
            || *kinematic_odometry_noise != self.kinematic_odometry_noise
            || *accelerometer != self.accelerometer
            || *imu_bias != self.imu_bias
            || *imu != self.imu
            || *initial_height_sigma != self.initial_height_sigma
            || *initial_velocity_sigma != self.initial_velocity_sigma
            || *accelerometer_process_noise_variance != self.accelerometer_process_noise_variance
            || *visual_feature_noise_variance != self.visual_feature_noise_variance
        {
            return Err(
                "localization timing, model, calibration, noise and input changes require restart"
                    .into(),
            );
        }
        Ok(())
    }

    fn validate_durations(&self) -> Result<(), String> {
        let t = &self.timing;
        let check = |name: &str, duration: Duration| {
            if duration.is_zero() || duration.as_nanos() > i64::MAX as u128 {
                return Err(format!("{name} must fit in positive signed nanoseconds"));
            }
            Ok(())
        };
        check("timing.announcement_lag", t.announcement_lag)?;
        check("timing.max_imu_gap", t.max_imu_gap)?;
        check("timing.max_camera_gap", t.max_camera_gap)?;
        check(
            "timing.startup_kinematics_freshness",
            t.startup_kinematics_freshness,
        )?;
        check("diagnostic_interval", self.diagnostic_interval)?;
        check("imu.reference_duration", self.imu.reference_duration)?;
        // ROS-Z cannot finalize a sample until the announcement window closes.
        for (name, timeout) in [
            ("tracking_timeout", self.tracking_timeout),
            ("visual_tracking_timeout", self.visual_tracking_timeout),
        ] {
            check(name, timeout)?;
            if timeout <= t.announcement_lag {
                return Err(format!("{name} must exceed timing.announcement_lag"));
            }
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        self.validate_durations()?;
        let v = &self.visual;
        if v.min_associations < 3 || v.max_associations < v.min_associations {
            return Err("visual requires 3 <= min_associations <= max_associations".into());
        }
        if !positive_finite(&[
            v.min_reprojection_depth,
            f64::from(v.min_detection_separation_px),
            f64::from(v.min_landmark_separation_m),
            v.min_downward_ray,
            self.recovery_height_gate,
        ]) {
            return Err("visual minima and recovery_height_gate must be finite and > 0".into());
        }
        let i = &self.inputs;
        if [i.imu_queue, i.camera_cache, i.field_cache].contains(&0) {
            return Err("imu_queue, camera_cache and field_cache must be positive".into());
        }
        for angle in [self.max_heading_error, self.max_tilt_error] {
            if !(angle > 0.0 && angle < std::f64::consts::FRAC_PI_2) {
                return Err("max_heading_error and max_tilt_error must be in (0, pi/2)".into());
            }
        }
        let drift = self.max_heading_reference_drift_per_second;
        if !drift.is_finite() || drift < 0.0 {
            return Err("max_heading_reference_drift_per_second must be finite and >= 0".into());
        }
        self.validate_model()
    }

    fn validate_model(&self) -> Result<(), String> {
        let m = &self.model;
        if !m.gravity.is_finite() || m.gravity <= 0.0 {
            return Err("model.gravity must be finite and positive".into());
        }
        if !positive_finite(&[self.accelerometer_process_noise_variance]) {
            return Err("accelerometer_process_noise_variance must be finite and > 0".into());
        }
        if !positive_finite(&[self.visual_feature_noise_variance]) {
            return Err("visual_feature_noise_variance must be finite and > 0".into());
        }
        if !positive_with_normal_squares(&[
            m.foot_sigma,
            m.visual_odometry_sigma,
            m.alignment_translation_random_walk,
            m.alignment_yaw_random_walk,
            self.visual.max_rms_px,
            self.initial_height_sigma,
            self.initial_velocity_sigma,
        ]) {
            return Err("sigmas, drift and max_rms_px must be positive with normal squares".into());
        }
        let imu = &self.imu;
        let bias = &self.imu_bias;
        if !positive_with_normal_squares(&[
            imu.gyroscope_noise_density,
            imu.integration_noise_density,
            imu.tilt_sigma,
            bias.accelerometer_initial_sigma,
            bias.gyroscope_initial_sigma,
            bias.accelerometer_random_walk,
            bias.gyroscope_random_walk,
        ]) {
            return Err("imu and imu_bias noise must be positive with normal squares".into());
        }
        if let Some(noise) = &self.kinematic_odometry_noise {
            if !positive_with_normal_squares(noise.position_sigma.as_slice()) {
                return Err("position_sigma must be positive with normal squares".into());
            }
            if !positive_finite(noise.translation_variance_per_second.as_slice()) {
                return Err("translation_variance_per_second must be finite and positive".into());
            }
        }
        if let Some(a) = &self.accelerometer {
            if !a.bias.inner.iter().all(|v| v.is_finite())
                || !a.position.inner.iter().all(|v| v.is_finite())
            {
                return Err("accelerometer bias and position must be finite".into());
            }
            if !positive_finite(a.scale.as_slice()) {
                return Err("accelerometer.scale must be finite and positive".into());
            }
            if !positive_with_normal_squares(&[a.noise_density]) {
                return Err("accelerometer.noise_density must be > 0 with a normal square".into());
            }
        }
        Ok(())
    }
}

fn positive_finite(values: &[f64]) -> bool {
    values.iter().all(|&v| v > 0.0 && v.is_finite())
}

fn positive_with_normal_squares(values: &[f64]) -> bool {
    values.iter().all(|&v| v > 0.0 && v.powi(2).is_normal())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::{
        AccelerometerParameters, Localization3dParameters,
        test_support::{accelerometer, parameters},
    };

    #[test]
    fn deployed_config_is_valid() {
        let configured: Localization3dParameters = json5::from_str(include_str!(
            "../../../../etc/parameters/base/localization3d.json5"
        ))
        .unwrap();
        configured.validate().unwrap();
    }

    #[test]
    fn restart_required_settings() {
        let configured = parameters();
        let mut update = configured.clone();
        update.diagnostic_interval = Duration::from_millis(50);
        update.visual_tracking_timeout = Duration::from_secs(3);
        assert!(configured.validate_update(&update).is_ok());
        update.timing.announcement_lag = Duration::from_millis(50);
        assert!(configured.validate_update(&update).is_err());
        let mut invalid = configured.clone();
        invalid.visual.min_associations = 2;
        assert!(invalid.validate().is_err());
        invalid = configured.clone();
        invalid.inputs.imu_queue = 0;
        assert!(invalid.validate().is_err());
        let mut long_timeout = configured.clone();
        long_timeout.tracking_timeout = Duration::from_secs(48 * 3600);
        assert!(long_timeout.validate().is_ok());
        assert!(configured.validate_update(&long_timeout).is_err());
    }

    #[test]
    fn validation_rejects_invalid_noise_and_timer_ranges() {
        let mut parameters = parameters();
        parameters.visual_feature_noise_variance = 10000.0;
        for value in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut invalid = parameters.clone();
            invalid.imu_bias.accelerometer_initial_sigma = value;
            assert!(invalid.validate().is_err());
            invalid = parameters.clone();
            invalid.imu_bias.gyroscope_random_walk = value;
            assert!(invalid.validate().is_err());
        }
        let mut calibrated = parameters.clone();
        calibrated.accelerometer = Some(accelerometer());
        assert!(calibrated.validate().is_ok());
        calibrated.accelerometer.as_mut().unwrap().scale.x = 0.0;
        assert!(calibrated.validate().is_err());
        calibrated.accelerometer = Some(AccelerometerParameters {
            noise_density: f64::NAN,
            ..accelerometer()
        });
        assert!(calibrated.validate().is_err());
        for error in [0.0, f64::NAN, std::f64::consts::FRAC_PI_2] {
            let mut invalid = parameters.clone();
            invalid.max_heading_error = error;
            assert!(invalid.validate().is_err());
        }
        for drift in [-1.0, f64::INFINITY, f64::NAN] {
            let mut invalid = parameters.clone();
            invalid.max_heading_reference_drift_per_second = drift;
            assert!(invalid.validate().is_err());
        }
        parameters.accelerometer_process_noise_variance = 1.0e-250;
        let mut invalid = parameters.clone();
        invalid.imu.integration_noise_density = 1.0e-250;
        assert!(invalid.validate().is_err());
        invalid = parameters.clone();
        invalid.visual_feature_noise_variance = f64::INFINITY;
        assert!(invalid.validate().is_err());
        let tick = Duration::from_nanos(1);
        let lag = parameters.timing.announcement_lag;
        let max = Duration::from_nanos(i64::MAX as u64);
        parameters.diagnostic_interval = max;
        parameters.tracking_timeout = lag + tick;
        parameters.visual_tracking_timeout = lag + tick;
        assert!(parameters.validate().is_ok());
        for timeout in [Duration::ZERO, lag - tick, lag, max + tick] {
            let mut invalid = parameters.clone();
            invalid.tracking_timeout = timeout;
            assert!(invalid.validate().is_err());
            invalid = parameters.clone();
            invalid.visual_tracking_timeout = timeout;
            assert!(parameters.validate_update(&invalid).is_err());
        }
        for interval in [Duration::ZERO, max + tick] {
            parameters.diagnostic_interval = interval;
            assert!(parameters.validate().is_err());
        }
    }
}
