use crate::profiles::Profile;
use color_eyre::Result;
use ros_z::prelude::*;
use std::path::PathBuf;
#[derive(Clone)]
pub struct Configuration {
    pub referee: crate::RefereeMode,
    pub competition: crate::Competition,
    pub parameter_root: PathBuf,
    pub model_directory: PathBuf,
    pub router: Option<String>,
    pub location: String,
    pub robot_count: u8,
    pub opponent_count: u8,
    pub field: crate::FieldConfiguration,
    pub profile: Profile,
    /// Overrides the recording parameter for this session; None uses the parameter layers.
    pub mcap_enabled: Option<bool>,
}

pub(crate) fn write_calibration(root: &std::path::Path) -> Result<()> {
    // Calibrate the unmodified checks against our SDK Prepare pose, not a recorded robot.
    let pose: kinematics::joints::Joints = crate::simulated_sdk::PREPARE_POSE.into_iter().collect();
    let motors = pose.map(|position| booster::MotorState {
        position,
        ..Default::default()
    });
    std::fs::write(
        root.join("safe_pose_checker.json5"),
        serde_json::to_vec(&serde_json::json!({
            "prep_mode_serial_motor_states": motors,
            "prep_mode_imu_state": { "rpy": [0,0,0], "gyro": [0,0,0], "acc": [0,0,9.81] }
        }))?,
    )?;
    std::fs::write(
        root.join("fall_detection.json5"),
        serde_json::to_vec(&serde_json::json!({"standing_up": {"start_pose": pose.body()}}))?,
    )?;
    Ok(())
}

pub(crate) fn transport(router: Option<&str>) -> Result<ContextBuilder> {
    let config = match router {
        Some(endpoint) => crate::transport::isolated_client_config(endpoint)
            .map_err(|error| color_eyre::eyre::eyre!("{error}"))?,
        None => ros_z::config::isolated_config(),
    };
    Ok(ContextBuilder::default().with_zenoh_config(config))
}

#[cfg(test)]
pub(crate) fn test_router() -> ContextBuilder {
    ContextBuilder::default().with_zenoh_config(crate::transport::loopback_router_config())
}
