//! Resolve named teams into external players only once a match has been requested.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

use clap::ValueEnum;
use color_eyre::{Result, eyre::ensure};

mod packages;
mod progress;
pub use progress::BuildProgress;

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
    #[value(name = "roboeireann", aliases = ["robo-eireann", "RoboÉireann", "roboéireann"])]
    RoboEireann,
}

impl TeamChoice {
    pub fn name(self) -> &'static str {
        match self {
            Self::Hulks => "HULKs",
            Self::Bhuman => "B-Human",
            Self::Nubots => "NUbots",
            Self::RoboEireann => "RoboÉireann",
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
    /// Validate overrides and collect the actual packages before starting any builds.
    pub fn roster_plan(&self) -> Result<RosterPlan> {
        self.teams.plan(
            [self.robot_count, self.opponent_count],
            self.player_options.clone(),
        )
    }

    /// Resolve a lineup with a caller-provided package lookup.
    pub fn roster(
        &self,
        prepare: impl FnMut(TeamChoice) -> Result<(PathBuf, PathBuf)>,
    ) -> Result<Roster> {
        self.roster_plan()?.resolve(prepare)
    }
}

pub struct RosterPlan {
    pub names: TeamNames,
    teams: BTreeMap<TeamChoice, Vec<RobotId>>,
    options: PlayerOptions,
}

impl TeamSelection {
    pub fn roster(
        self,
        counts: [u8; 2],
        options: PlayerOptions,
        prepare: impl FnMut(TeamChoice) -> Result<(PathBuf, PathBuf)>,
    ) -> Result<Roster> {
        self.plan(counts, options)?.resolve(prepare)
    }

    pub(crate) fn plan(self, counts: [u8; 2], options: PlayerOptions) -> Result<RosterPlan> {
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
        ensure!(
            !options.world
                || !options.overrides.is_empty()
                || teams.contains_key(&TeamChoice::Bhuman),
            "--world requires B-Human or a custom match client"
        );
        ensure!(
            options.timeout.is_none() || !options.overrides.is_empty() || !teams.is_empty(),
            "--external-timeout-ms requires an external player"
        );
        Ok(RosterPlan {
            names,
            teams,
            options,
        })
    }
}

impl RosterPlan {
    pub fn prepare(
        self,
        root: &Path,
        build_log: bool,
        cancelled: Option<&AtomicBool>,
        mut report: impl FnMut(&BuildProgress),
    ) -> Result<Roster> {
        let queue: Vec<_> = self.teams.keys().copied().collect();
        self.resolve(|team| {
            packages::prepare(root, team, &queue, build_log, cancelled, &mut report)
        })
    }

    fn resolve(
        self,
        mut prepare: impl FnMut(TeamChoice) -> Result<(PathBuf, PathBuf)>,
    ) -> Result<Roster> {
        let Self {
            names,
            teams,
            options,
        } = self;
        let mut slots = options.overrides;
        for (team, ids) in teams {
            let (executable, directory) = prepare(team)?;
            let mut player = ExternalPlayer::new(executable, directory);
            player.packaged = true;
            player.reply_timeout = options.timeout;
            if team == TeamChoice::Nubots {
                player.default_camera_features = crate::CameraFeatures::ObjectsOnly;
                // Native relocalization can take several seconds of wall time.
                player.reply_timeout.get_or_insert(Duration::from_secs(15));
            } else if team == TeamChoice::Bhuman {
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
