//! Local K1 simulation.
mod demand;
mod field;
pub use field::{BallSize, FieldConfiguration};
mod behavior_inputs;
mod bevy_mujoco;
mod observations;
mod parameters;
mod profiles;
mod readiness;
mod reference;
mod robot_io;
mod robotics;
mod scene;
mod sensors;
mod simulated_sdk;
pub mod transport;
mod whistle;

pub use profiles::{Estimators, Profile};
