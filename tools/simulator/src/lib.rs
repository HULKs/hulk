//! Local K1 simulation.
mod demand;
mod field;
mod network;
mod team;
pub use field::{BallSize, FieldConfiguration};
pub use team::{RobotId, TeamId, robot_id, robot_namespace};
mod autoref;
mod behavior_inputs;
mod bevy_mujoco;
mod observations;
mod parameters;
pub use autoref::{Competition, Division, RefereeMode};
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
