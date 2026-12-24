//! Local K1 simulation.
mod controller;
mod demand;
mod field;
mod headless;
pub use headless::run_headless;
mod network;
mod team;
pub use field::{BallSize, FieldConfiguration};
pub use team::{RobotId, TeamId, robot_id, robot_namespace};
mod autoref;
mod behavior_inputs;
mod bevy_mujoco;
mod buttons;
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
pub mod setup;
mod simulated_sdk;
mod simulation;
mod telemetry;
mod theme;
pub mod transport;
mod whistle;

pub use profiles::{Estimators, Profile};
pub use robotics::Configuration;
pub use scene::Graphics;
pub use telemetry::finish_recordings;

#[derive(bevy::ecs::schedule::ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
struct MatchStart;
