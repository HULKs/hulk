use clap::{Args, ValueEnum};
use serde::Deserialize;

/// Options for selecting the build environment and execution host.
#[derive(Args, Debug, Clone)]
pub struct EnvironmentArguments {
    /// Select the Cargo build environment
    #[arg(long, value_enum)]
    pub env: Option<Environment>,
    /// Run on a remote machine using scripts/remote_workspace
    #[arg(long, visible_alias = "fern", visible_alias = "fernbedienung")]
    pub remote: bool,
}

/// Environments in which Pepsi can run Cargo.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Environment {
    /// Use Cargo from the execution host's PATH.
    #[default]
    PathCargo,
    /// Use the workstation Nix shell.
    NativeSdk,
    /// Use the robot SDK Nix shell.
    RobotSdk,
    /// Use the head SDK Nix shell.
    HeadSdk,
}
