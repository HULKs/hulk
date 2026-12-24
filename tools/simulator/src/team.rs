use crate::{
    network::Network,
    robotics::{Configuration, RobotSettings, Robotics},
};
use bevy::prelude::*;
use color_eyre::{
    Result,
    eyre::{ensure, eyre},
};
use ros_z::time::Clock;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::runtime::Handle;

#[derive(Clone)]
pub(crate) struct Member {
    pub id: RobotId,
    pub io: Robotics,
    pub entity: Option<Entity>,
    pub pose: Transform,
    _network: Arc<crate::network::Connection>,
}
#[derive(Resource, Clone)]
pub(crate) struct Team(Arc<Inner>);
struct Inner {
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    runtime: Handle,
    configuration: Configuration,
    clock: Clock,
    recording_directory: std::path::PathBuf,
    referee: Option<crate::autoref::AutoRef>,
    network: tokio::sync::Mutex<Network>,
    members: Mutex<BTreeMap<RobotId, Member>>,
    selected: Mutex<RobotId>,
    controller: Mutex<Option<crate::controller::Controller>>,
}
impl Team {
    pub async fn new(runtime: Handle, configuration: Configuration) -> Result<Self> {
        Self::new_cancellable(
            runtime,
            configuration,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
    }
    pub async fn new_cancellable(
        runtime: Handle,
        configuration: Configuration,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Self> {
        ensure!(
            (1..=5).contains(&configuration.robot_count),
            "Choose one to five robots"
        );
        ensure!(
            configuration.opponent_count <= 5,
            "Choose zero to five opponents"
        );
        let field = &configuration.field;
        field.validate().map_err(|error| eyre!(error))?;
        let clock = Clock::logical(Clock::wallclock().now());
        let recording_directory = crate::telemetry::session(&configuration, &clock)?;
        let mut referee = if configuration.referee == crate::RefereeMode::Automatic {
            Some(crate::autoref::AutoRef::new(&configuration).await?)
        } else {
            None
        };
        let network = if let Some(referee) = &mut referee {
            let network = Network::automatic(referee.network()).await?;
            referee.connect(network.address()?, clock.clone());
            network
        } else {
            Network::new(3838, 3939).await?
        };
        let team = Self(Arc::new(Inner {
            cancelled,
            runtime,
            clock,
            recording_directory,
            network: tokio::sync::Mutex::new(network),
            referee,
            members: Mutex::new(BTreeMap::new()),
            selected: Mutex::new(RobotId::FIRST),
            controller: Mutex::new(None),
            configuration: configuration.clone(),
        }));
        // Initial players have fixed, distinct identities and a frozen shared clock.
        // Allocate network endpoints serially, then warm their independent stacks
        // concurrently. Dynamic additions still serialize allocation and startup.
        let mut initial = Vec::new();
        for (side, count) in [
            (TeamId::Hulks, configuration.robot_count),
            (TeamId::Opponents, configuration.opponent_count),
        ] {
            for index in 0..count {
                let connection = Arc::new(team.0.network.lock().await.add_robot(side).await?);
                initial.push((
                    RobotId {
                        team: side,
                        number: index + 1,
                    },
                    on_field_side(spawn_pose(&field.dimensions, index), side.default_away()),
                    connection,
                ));
            }
        }
        std::thread::scope(|scope| -> Result<()> {
            let workers: Vec<_> = initial
                .into_iter()
                .map(|(id, pose, connection)| {
                    let team = &team;
                    scope.spawn(move || {
                        let result = team
                            .runtime()
                            .block_on(team.add_connected(id, pose, connection));
                        if result.is_err() {
                            team.cancel();
                        }
                        result
                    })
                })
                .collect();
            // Join every initializer before releasing the team or its recorder owners.
            let results: Vec<_> = workers.into_iter().map(|worker| worker.join()).collect();
            for result in results {
                result.map_err(|_| eyre!("Robot initialization panicked"))??;
            }
            Ok(())
        })?;
        for member in team.0.members.lock().unwrap().values_mut() {
            if member.io.away() != member.id.team.default_away() {
                member.pose = on_field_side(member.pose, true);
            }
        }
        Ok(team)
    }

    pub async fn enable_controller(&self) -> Result<()> {
        let ids = self.members().into_iter().map(|member| member.id);
        let controller = crate::controller::Controller::new(
            self.configuration().router.as_deref(),
            ids,
            controller_handler::run_boxed,
        )
        .await?;
        *self.0.controller.lock().unwrap() = Some(controller);
        Ok(())
    }
    pub fn referee(&self) -> Option<&crate::autoref::AutoRef> {
        self.0.referee.as_ref()
    }
    pub fn poll_controller(&self) -> Option<String> {
        if let Some(error) = self.referee().and_then(|r| r.poll()) {
            return Some(error);
        }
        crate::controller::Controller::poll(&self.0.controller, self.runtime())
    }
    pub fn now(&self) -> ros_z::time::Time {
        self.0.clock.now()
    }
    pub fn advance(&self, period: std::time::Duration) -> Result<()> {
        // Serialize joining a new robot with the clock update, so it cannot
        // miss a tick between finishing its private startup and being inserted.
        let members = self.0.members.lock().unwrap();
        let time = self.0.clock.advance(period)?;
        for member in members.values() {
            member.io.synchronize_time(time)?;
        }
        Ok(())
    }
    pub fn cancel(&self) {
        self.0
            .cancelled
            .store(true, std::sync::atomic::Ordering::Release);
    }
    pub fn runtime(&self) -> &Handle {
        &self.0.runtime
    }
    pub fn recording_directory(&self) -> &std::path::Path {
        &self.0.recording_directory
    }
    pub fn configuration(&self) -> &Configuration {
        &self.0.configuration
    }
    pub fn members(&self) -> Vec<Member> {
        self.0.members.lock().unwrap().values().cloned().collect()
    }
    pub fn selected(&self) -> Option<Member> {
        self.0
            .members
            .lock()
            .unwrap()
            .get(&*self.0.selected.lock().unwrap())
            .cloned()
    }
    pub fn select(&self, id: RobotId) {
        if let Some(controller) = self.0.controller.lock().unwrap().as_ref() {
            controller.select(Some(id));
        }
        *self.0.selected.lock().unwrap() = id;
    }
    pub fn away(&self, side: TeamId) -> bool {
        let members = self.members();
        members
            .iter()
            .find(|member| member.id.team == side)
            .map(|member| member.io.away())
            .or_else(|| members.first().map(|member| !member.io.away()))
            .unwrap_or(side.default_away())
    }
    pub fn starting_pose(&self, id: RobotId, slot: Transform) -> Transform {
        self.referee().map_or(slot, |referee| {
            referee.engine.lock().unwrap().starting_pose(id, slot)
        })
    }
    pub fn bind(&self, id: RobotId, entity: Entity) {
        self.0.members.lock().unwrap().get_mut(&id).unwrap().entity = Some(entity);
    }
    pub async fn add(&self, side: TeamId, pose: Transform) -> Result<RobotId> {
        ensure!(
            !self.0.cancelled.load(std::sync::atomic::Ordering::Acquire),
            "Simulator stopped"
        );
        // Serializes allocation and startup, including dynamic additions.
        let mut network = self.0.network.lock().await;
        let number = (1..=5)
            .find(|number| {
                !self.0.members.lock().unwrap().contains_key(&RobotId {
                    team: side,
                    number: *number,
                })
            })
            .ok_or_else(|| eyre!("All five player numbers are in use"))?;
        let id = RobotId { team: side, number };
        let connection = Arc::new(network.add_robot(side).await?);
        self.add_connected(id, pose, connection).await?;
        if let Some(referee) = self.referee() {
            referee.engine.lock().unwrap().add_player(id);
        }
        Ok(id)
    }
    async fn add_connected(
        &self,
        id: RobotId,
        pose: Transform,
        connection: Arc<crate::network::Connection>,
    ) -> Result<RobotId> {
        let player = [
            hsl_network_messages::PlayerNumber::One,
            hsl_network_messages::PlayerNumber::Two,
            hsl_network_messages::PlayerNumber::Three,
            hsl_network_messages::PlayerNumber::Four,
            hsl_network_messages::PlayerNumber::Five,
        ][usize::from(id.number - 1)];
        let io = Robotics::new_robot(
            self.0.configuration.clone(),
            RobotSettings {
                recording_directory: crate::telemetry::robot_directory(
                    &self.0.recording_directory,
                    &robot_namespace(id),
                )?,
                player,
                id,
                clock: Clock::logical(self.now() - crate::simulation::STARTUP_WARMUP),
                ports: connection.ports,
            },
        )
        .await?;
        let pose = self.starting_pose(id, pose);
        crate::simulation::bootstrap(&io, pose, &self.0.clock, &self.0.cancelled)
            .inspect_err(|error| io.report_startup_error(error))?;
        let member = Member {
            id,
            io,
            entity: None,
            pose,
            _network: connection,
        };
        if let Some(controller) = self.0.controller.lock().unwrap().as_ref() {
            controller.add(id);
        }
        let mut members = self.0.members.lock().unwrap();
        member
            .io
            .synchronize_time(self.now())
            .inspect_err(|error| member.io.report_startup_error(error))?;
        members.insert(id, member);
        Ok(id)
    }
}
/// A team keeps its wire identity separate from its readable transport namespace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TeamId {
    #[default]
    Hulks,
    Opponents,
}
impl TeamId {
    pub const ALL: [Self; 2] = [Self::Hulks, Self::Opponents];
    pub fn name(self) -> &'static str {
        match self {
            Self::Hulks => "hulks",
            Self::Opponents => "opponents",
        }
    }
    pub fn wire_number(self) -> u8 {
        match self {
            Self::Hulks => 24,
            Self::Opponents => 5,
        }
    }
    pub fn default_away(self) -> bool {
        self == Self::Opponents
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RobotId {
    pub team: TeamId,
    pub number: u8,
}
impl RobotId {
    pub const FIRST: Self = Self {
        team: TeamId::Hulks,
        number: 1,
    };
}
impl std::fmt::Display for RobotId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.team.name(), self.number)
    }
}
pub fn robot_namespace(id: RobotId) -> String {
    format!("/{id}")
}
pub fn robot_id(namespace: &str) -> Option<RobotId> {
    let (team, number) = namespace.trim_start_matches('/').split_once('/')?;
    let team = TeamId::ALL
        .into_iter()
        .find(|candidate| candidate.name() == team)?;
    let number = number
        .parse::<u8>()
        .ok()
        .filter(|number| (1..=5).contains(number))?;
    Some(RobotId { team, number })
}
pub(crate) fn spawn_pose(field: &types::field_dimensions::FieldDimensions, index: u8) -> Transform {
    let side = if index.is_multiple_of(2) { 1.0 } else { -1.0 };
    Transform::from_xyz(
        -field.length / 2.0 + 0.5 + f32::from(index / 2) * 0.9,
        0.0,
        side * field.width / 2.0,
    )
    .with_rotation(Quat::from_rotation_y(side * std::f32::consts::FRAC_PI_2))
}
pub(crate) fn on_field_side(mut pose: Transform, away: bool) -> Transform {
    if away {
        pose.translation.x = -pose.translation.x;
        pose.translation.z = -pose.translation.z;
        pose.rotation = Quat::from_rotation_y(std::f32::consts::PI) * pose.rotation;
    }
    pose
}
pub(crate) fn vacant_spawn(
    field: &types::field_dimensions::FieldDimensions,
    occupied: &[Transform],
    away: bool,
) -> Option<Transform> {
    for side in 0..2 {
        for slot in 0..((field.length / 2.0 - 0.5) / 0.9).ceil() as u8 {
            let pose = on_field_side(spawn_pose(field, slot * 2 + side), away);
            if occupied.iter().all(|other| {
                let delta = pose.translation - other.translation;
                Vec2::new(delta.x, delta.z).length() >= 0.8
            }) {
                return Some(pose);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initial_and_dynamic_slots_stay_in_own_half_and_avoid_occupied_positions() {
        let field = crate::FieldConfiguration::load(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../etc/parameters")
                .as_path(),
            "hsl_small",
        )
        .unwrap()
        .dimensions;
        let occupied: Vec<_> = (0..5).map(|i| spawn_pose(&field, i)).collect();
        assert_eq!(occupied.iter().filter(|p| p.translation.z > 0.0).count(), 3);
        assert!(occupied.iter().all(|p| p.translation.x < 0.0));
        let next = vacant_spawn(&field, &occupied, false).unwrap();
        assert!(next.translation.x < 0.0);
        assert!(
            occupied
                .iter()
                .all(|p| p.translation.distance(next.translation) >= 0.8)
        );
        assert!(vacant_spawn(&field, &[], true).unwrap().translation.x > 0.0);
    }
}
