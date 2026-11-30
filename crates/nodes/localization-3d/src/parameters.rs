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
