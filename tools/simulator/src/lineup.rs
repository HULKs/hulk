//! Translate team names and individual overrides into the simulator's fixed match slots.
use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use clap::Args;
use color_eyre::{Result, eyre::ensure};
use simulator::{
    ExternalPlayer, RobotId,
    team_selection::{PlayerOptions, TeamChoice, TeamSelection},
};

fn parse_player(value: &str) -> Result<(RobotId, PathBuf), String> {
    let (slot, path) = value
        .split_once('=')
        .filter(|(_, path)| !path.is_empty())
        .ok_or("expected a player and executable, e.g. opponents/1=./player")?;
    let id = simulator::robot_id(slot)
        .ok_or_else(|| format!("unknown player '{slot}', use hulks/1..5 or opponents/1..5"))?;
    Ok((id, path.into()))
}

#[derive(Args)]
pub struct Lineup {
    /// Home team. Defaults to HULKs.
    #[arg(long, value_name = "TEAM", ignore_case = true)]
    pub home: Option<TeamChoice>,
    /// Away team. Defaults to the same player count as the home team.
    #[arg(long, visible_alias = "away", value_name = "TEAM", ignore_case = true)]
    pub vs: Option<TeamChoice>,
    /// Replace one slot, e.g. opponents/1=./player. Repeat for more slots.
    #[arg(long, value_name = "SIDE/N=PATH", value_parser = parse_player, help_heading = "Custom clients")]
    external_player: Vec<(RobotId, PathBuf)>,
    /// Allow B-Human and custom clients to request ground truth. NUbots and RoboÉireann use percepts.
    #[arg(long = "world", visible_alias = "external-world")]
    world: bool,
    /// Run a single motion client headlessly, without match or world data.
    #[arg(long, value_name = "PATH", help_heading = "Custom clients",
        conflicts_with_all = ["mcap_enabled", "profile", "port", "start", "home", "vs", "players", "external_player", "world"])]
    pub external: Option<PathBuf>,
    /// Working directory for custom clients (defaults to the current directory).
    #[arg(long, value_name = "DIR", help_heading = "Custom clients")]
    external_cwd: Option<PathBuf>,
    /// Reply deadline in wall-clock milliseconds (1000, or 15000 for NUbots).
    #[arg(long, value_name = "MS", help_heading = "Custom clients")]
    external_timeout_ms: Option<NonZeroU32>,
}

impl Lineup {
    pub fn teams(&self) -> TeamSelection {
        TeamSelection {
            home: self.home.unwrap_or_default(),
            away: self.vs.unwrap_or_default(),
        }
    }

    pub fn named(&self) -> bool {
        self.home.is_some() || self.vs.is_some()
    }

    pub fn starts_match(&self) -> bool {
        self.named() || !self.external_player.is_empty()
    }

    pub fn directory(&self) -> &Path {
        self.external_cwd.as_deref().unwrap_or(Path::new("."))
    }

    pub fn timeout(&self) -> Option<Duration> {
        self.external_timeout_ms
            .map(|ms| Duration::from_millis(ms.get().into()))
    }

    pub fn options(&self) -> Result<PlayerOptions> {
        ensure!(
            self.external_cwd.is_none() || !self.external_player.is_empty(),
            "--external-cwd requires --external-player or --external"
        );
        let directory = self.directory();
        ensure!(
            directory.is_dir(),
            "No working directory at {}",
            directory.display()
        );
        let mut slots = BTreeMap::new();
        for (id, executable) in &self.external_player {
            ensure!(
                executable
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0),
                "No executable at {}",
                executable.display()
            );
            let player = ExternalPlayer {
                world: self.world,
                reply_timeout: self.timeout(),
                ..ExternalPlayer::new(executable, directory)
            };
            let previous = slots.insert(*id, player);
            ensure!(previous.is_none(), "Duplicate external player {id}");
        }
        Ok(PlayerOptions {
            overrides: slots,
            world: self.world,
            timeout: self.timeout(),
        })
    }
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
