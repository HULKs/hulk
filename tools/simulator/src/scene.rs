pub mod ball;
pub mod field;
pub mod goal;
pub mod object;
pub mod robot;

use bevy::prelude::Resource;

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
