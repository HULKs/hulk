//! Adapt upstream match state and referee decisions to simulator physics and transport.
pub(crate) mod calls;
mod engine;
#[cfg(test)]
mod tests;
pub(crate) mod transport;

use crate::TeamId;
pub(crate) use engine::{Ball, Engine, Robot, Snapshot};
use game_controller_core::types::Side;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum RefereeMode {
    #[default]
    External,
    Automatic,
}
/// HSL division; field size is chosen separately because divisions share fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Division {
    Small,
    Middle,
    Large,
}
impl Division {
    pub const ALL: [Self; 3] = [Self::Small, Self::Middle, Self::Large];
    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Middle => "Middle",
            Self::Large => "Large",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Competition {
    pub division: Division,
    pub advanced: bool,
}

impl Default for Competition {
    fn default() -> Self {
        Self {
            division: Division::Middle,
            advanced: true,
        }
    }
}

impl Competition {
    pub fn label(self) -> String {
        let level = if self.advanced {
            "Advanced"
        } else {
            "Foundation"
        };
        format!("{} - {level}", self.division.label())
    }

    /// The controller starts higher player numbers as substitutes.
    pub fn players(self) -> u8 {
        match (self.division, self.advanced) {
            (Division::Small, true) => 7,
            (Division::Small, false) => 4,
            (_, true) => 5,
            (_, false) => 3,
        }
    }

    fn params(self) -> Result<game_controller_core::types::CompetitionParams, serde_yaml::Error> {
        use game_controller_core::types::{CompetitionParams, Division as HslDivision};
        // At the pinned GameController revision, only these three fields differ
        // across the six config/*/params.yaml files. Keep one upstream file intact.
        Ok(CompetitionParams {
            name: self.label(),
            division: match self.division {
                Division::Small => HslDivision::Small,
                Division::Middle => HslDivision::Middle,
                Division::Large => HslDivision::Large,
            },
            players_per_team: self.players(),
            ..serde_yaml::from_str(include_str!("middle_advanced.yaml"))?
        })
    }
}
pub(crate) fn side(team: TeamId) -> Side {
    match team {
        TeamId::Hulks => Side::Home,
        TeamId::Opponents => Side::Away,
    }
}

pub(crate) fn team(side: Side) -> TeamId {
    match side {
        Side::Home => TeamId::Hulks,
        Side::Away => TeamId::Opponents,
    }
}
