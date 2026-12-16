use coordinate_systems::Robot;
use linear_algebra::Vector3;
use ros_z::{Message, time::Time};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, Message)]
pub struct ImuBiasEstimate {
    pub gyroscope: Vector3<Robot, f64>,
    pub accelerometer: Vector3<Robot, f64>,
    /// 6×6 covariance by row, with gyro axes first and accelerometer axes last.
    pub covariance: [[f64; 6]; 6],
}

#[derive(Debug, Clone, Serialize, Deserialize, Message)]
pub struct EkfDiagnostics {
    pub time: Time,
    pub epoch: u64,
    pub duration: Duration,
    pub state_count: usize,
    pub measurement_count: usize,
    pub imu_bias: ImuBiasEstimate,
}
