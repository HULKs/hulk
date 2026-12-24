pub mod ball;
pub mod command_vectors;
pub mod field;
pub mod goal;
mod mesh;
mod net;
pub mod object;
pub mod robot;
pub mod visual;

use bevy::prelude::*;

use crate::bevy_mujoco::{MujocoModelUpdateSet, MujocoPoseUpdateSet};

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    clap::ValueEnum,
)]
pub enum Quality {
    #[default]
    Full,
    Reduced,
}

#[derive(
    Resource, Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, clap::Args,
)]
#[serde(default)]
pub struct Graphics {
    /// Rendering quality for the Bevy window.
    #[arg(long = "graphics", value_enum, default_value_t)]
    pub quality: Quality,
    /// Show the stadium and sky around the field.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set, default_value_t = Self::default().stadium)]
    pub stadium: bool,
}

impl Default for Graphics {
    fn default() -> Self {
        Self {
            quality: Quality::default(),
            stadium: true,
        }
    }
}

pub struct ObjectsPlugin;

impl Plugin for ObjectsPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(command_vectors::CommandVectorsPlugin)
            .init_resource::<Graphics>()
            .init_resource::<ball::SpawnedBalls>()
            .add_observer(ball::record_spawn)
            .add_observer(ball::record_removal)
            .add_systems(
                PreUpdate,
                ball::update_physics
                    .run_if(resource_exists::<crate::team::Team>)
                    .before(MujocoModelUpdateSet),
            )
            .add_systems(
                Update,
                (
                    object::cleanup_parts,
                    robot::drive_ankles.after(MujocoPoseUpdateSet),
                ),
            );
    }
}
