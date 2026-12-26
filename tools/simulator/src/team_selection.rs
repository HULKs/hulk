//! Resolve named teams into external players only once a match has been requested.
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use clap::ValueEnum;
use color_eyre::{Result, eyre::ensure};

mod packages;
pub use packages::prepare_team;

use crate::{ExternalPlayer, RobotId, Roster, TeamId, TeamNames};

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    ValueEnum,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum TeamChoice {
    #[default]
    #[value(alias = "hulk")]
    Hulks,
    #[value(alias = "b-human")]
    Bhuman,
    Nubots,
}

impl TeamChoice {
    pub fn name(self) -> &'static str {
        match self {
            Self::Hulks => "HULKs",
            Self::Bhuman => "B-Human",
            Self::Nubots => "NUbots",
        }
    }
}

/// Only team identities are saved with the setup. Custom executables are CLI-only.
#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TeamSelection {
    pub home: TeamChoice,
    pub away: TeamChoice,
}

#[derive(Clone, Default)]
pub struct PlayerOptions {
    pub overrides: BTreeMap<RobotId, ExternalPlayer>,
    pub world: bool,
    pub timeout: Option<Duration>,
}

impl PlayerOptions {
    pub(crate) fn custom_count(&self, side: TeamId, count: u8) -> u8 {
        self.overrides
            .keys()
            .filter(|id| id.team == side && (1..=count).contains(&id.number))
            .count() as u8
    }

    pub(crate) fn custom_label(&self, side: TeamId, count: u8) -> Option<&'static str> {
        match self.custom_count(side, count) {
            0 => None,
            n if n == count => Some("Custom"),
            _ => Some("Mixed"),
        }
    }
}

impl crate::setup::Settings {
    /// Resolve the current counts and any per-slot overrides on every match start.
    pub fn roster(
        &self,
        prepare: impl FnMut(TeamChoice) -> Result<(PathBuf, PathBuf)>,
    ) -> Result<Roster> {
        self.teams.roster(
            [self.robot_count, self.opponent_count],
            self.player_options.clone(),
            prepare,
        )
    }
}

impl TeamSelection {
    pub fn roster(
        self,
        counts: [u8; 2],
        options: PlayerOptions,
        mut prepare: impl FnMut(TeamChoice) -> Result<(PathBuf, PathBuf)>,
    ) -> Result<Roster> {
        let mut teams = BTreeMap::<TeamChoice, Vec<RobotId>>::new();
        let sides = [
            (TeamId::Hulks, self.home, counts[0]),
            (TeamId::Opponents, self.away, counts[1]),
        ];
        for id in options.overrides.keys() {
            ensure!(
                sides
                    .iter()
                    .any(|&(side, _, count)| side == id.team && (1..=count).contains(&id.number)),
                "{id} is outside the match. Increase the player count or remove the override"
            );
        }
        let both_native = sides.iter().all(|(_, team, _)| *team == TeamChoice::Hulks);
        let names = TeamNames(sides.map(|(side, team, count)| {
            for number in 1..=count {
                let id = RobotId { team: side, number };
                if team != TeamChoice::Hulks && !options.overrides.contains_key(&id) {
                    teams.entry(team).or_default().push(id);
                }
            }
            options.custom_label(side, count).unwrap_or_else(|| {
                if both_native && side == TeamId::Opponents && options.overrides.is_empty() {
                    "Opponents"
                } else {
                    team.name()
                }
            })
        }));
        let mut slots = options.overrides;
        ensure!(
            !options.world || !slots.is_empty() || teams.contains_key(&TeamChoice::Bhuman),
            "--world requires B-Human or a custom match client"
        );
        ensure!(
            options.timeout.is_none() || !slots.is_empty() || !teams.is_empty(),
            "--external-timeout-ms requires an external player"
        );
        for (team, ids) in teams {
            let (executable, directory) = prepare(team)?;
            let mut player = ExternalPlayer::new(executable, directory);
            player.packaged = true;
            player.reply_timeout = options.timeout;
            if team == TeamChoice::Nubots {
                player.default_camera_features = crate::CameraFeatures::ObjectsOnly;
                // Native relocalization can take several seconds of wall time.
                player.reply_timeout.get_or_insert(Duration::from_secs(15));
            } else {
                player.world = options.world;
            }
            slots.extend(ids.into_iter().map(|id| (id, player.clone())));
        }
        Ok(Roster {
            names,
            players: slots,
        })
    }
}
