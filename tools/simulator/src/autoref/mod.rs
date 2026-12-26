//! Adapt upstream match state and referee decisions to simulator physics and transport.
pub(crate) mod calls;
pub(crate) mod desk;
mod engine;
mod physics;
#[cfg(test)]
mod tests;
pub(crate) mod transport;

use crate::TeamId;
pub(crate) use calls::short;
pub(crate) use engine::{Ball, Engine, Robot, Snapshot};
use game_controller_core::types::Side;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum RefereeMode {
    External,
    #[default]
    Automatic,
}
/// HSL division; field size is chosen separately because divisions share fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Division {
    Small,
    #[value(alias = "medium")]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::Args)]
pub struct Competition {
    /// HSL division for the automatic referee.
    #[arg(long, value_enum, default_value_t = Self::default().division)]
    pub division: Division,
    /// Use advanced rules (false selects foundation).
    #[arg(long, action = clap::ArgAction::Set, default_value_t = Self::default().advanced)]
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

pub(crate) struct AutoRef {
    pub engine: Arc<Mutex<Engine>>,
    transport: transport::Transport,
    observer: Mutex<physics::Observer>,
}
impl AutoRef {
    pub async fn new(
        configuration: &crate::Configuration,
        names: crate::TeamNames,
    ) -> color_eyre::Result<Self> {
        let engine = Arc::new(Mutex::new(Engine::new(
            configuration.competition,
            configuration.field.clone(),
            [configuration.robot_count, configuration.opponent_count],
            names,
        )?));
        let transport = transport::Transport::new(engine.clone()).await?;
        Ok(Self {
            engine,
            transport,
            observer: Mutex::new(physics::Observer::default()),
        })
    }
    pub fn network(&self) -> transport::Endpoints {
        self.transport.endpoints()
    }
    pub fn connect(&mut self, destination: std::net::SocketAddr, clock: ros_z::time::Clock) {
        self.transport
            .connect(destination, self.engine.clone(), clock);
    }
    pub fn poll(&self) -> Option<String> {
        self.transport.poll()
    }
    pub fn update(
        &self,
        world: &mut crate::bevy_mujoco::MujocoWorld,
        members: &[crate::team::Member],
        states: &mut crate::simulation::RobotStates,
        dt: std::time::Duration,
    ) -> Result<(), String> {
        self.observer.lock().unwrap().update(
            &mut self.engine.lock().unwrap(),
            world,
            members,
            states,
            dt,
        )
    }
    pub fn score(&self) -> [u8; 2] {
        let engine = self.engine.lock().unwrap();
        let teams = &engine.core.get_game(false).teams;
        [Side::Home, Side::Away].map(|side| teams[side].score)
    }
    /// Score and clock for the LED scoreboard in the scene.
    pub fn scoreboard(&self) -> [String; 2] {
        let engine = self.engine.lock().unwrap();
        desk::scoreboard(engine.core.get_game(false), engine.names)
    }
}
