use serde::{Deserialize, Serialize};

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ros_z::Message)]
pub enum FallDownStateType {
    IsReady = 0,
    IsFalling = 1,
    HasFallen = 2,
    IsGettingUp = 3,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ros_z::Message)]
pub struct FallDownState {
    pub fall_down_state: FallDownStateType,
    pub is_recovery_available: bool,
}
