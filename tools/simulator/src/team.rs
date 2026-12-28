pub(crate) use crate::driver::Driver;
use crate::{
    network::Network,
    parameters::{BallParameters, SimulatorParameters},
    robotics::{Configuration, HulkDriver, ObservationWorkers, RobotSettings},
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
use tokio::{runtime::Handle, sync::watch};

#[derive(Clone)]
pub(crate) struct Member {
    pub id: RobotId,
    pub io: Driver,
    pub jerseys: crate::network::Jerseys,
    pub entity: Option<Entity>,
    pub pose: Transform,
}

#[cfg(test)]
impl Member {
    pub(crate) fn hulk(&self) -> &HulkDriver {
        self.io.hulk().expect("HULK test player")
    }
    #[cfg(all(unix, feature = "external"))]
    pub(crate) fn into_external(self) -> Arc<crate::external::ExternalDriver> {
        let Driver::External(driver) = self.io else {
            panic!("expected external test player")
        };
        driver
    }
}

enum PlayerConnection {
    Hulk(Arc<crate::network::Connection>),
    #[cfg(all(unix, feature = "external"))]
    External(
        crate::ExternalPlayer,
        Arc<crate::network::external::Endpoint>,
    ),
}

#[derive(Resource, Clone)]
pub(crate) struct Team(Arc<Inner>);
enum ParameterSource {
    Live(ros_z::parameter::NodeParameters<SimulatorParameters>),
    #[cfg(all(unix, feature = "external"))]
    Fixed(Arc<SimulatorParameters>),
}

/// A launch-time roster. Names are for the display only, never for transport or routing.
#[derive(Default)]
pub struct Roster {
    pub names: TeamNames,
    #[cfg(all(unix, feature = "external"))]
    pub players: BTreeMap<RobotId, crate::ExternalPlayer>,
}

impl Configuration {
    fn player_ids(&self) -> impl Iterator<Item = RobotId> {
        TeamId::ALL
            .into_iter()
            .zip([self.robot_count, self.opponent_count])
            .flat_map(|(team, count)| (1..=count).map(move |number| RobotId { team, number }))
    }
}

impl Roster {
    pub fn print_twix(&self, configuration: &Configuration, headless: bool) -> Result<()> {
        let Some(endpoint) = &configuration.router else {
            return Ok(());
        };
        #[cfg(all(unix, feature = "external"))]
        let first = configuration
            .player_ids()
            .find(|id| !self.players.contains_key(id));
        #[cfg(not(all(unix, feature = "external")))]
        let first = Some(RobotId::FIRST);
        if let Some(first) = first {
            let prefix = if std::env::current_dir()? == configuration.paths.root {
                String::new()
            } else {
                let root = configuration
                    .paths
                    .root
                    .display()
                    .to_string()
                    .replace('\'', "'\\''");
                format!("cd '{root}' && ")
            };
            let target = if headless {
                format!(" /{first}")
            } else {
                String::new()
            };
            println!("Twix: {prefix}./twix{target} --connect {endpoint}");
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct TeamNames(pub [&'static str; 2]);

impl Default for TeamNames {
    fn default() -> Self {
        Self(["HULKs", "Opponents"])
    }
}

impl TeamNames {
    pub fn get(self, team: TeamId) -> String {
        self.label(team, false)
    }

    fn label(self, team: TeamId, compact: bool) -> String {
        let (name, side) = match team {
            TeamId::Hulks => (self.0[0], "Home"),
            TeamId::Opponents => (self.0[1], "Away"),
        };
        let name = match (compact, name) {
            (true, "Opponents") => "OPP",
            (true, "B-Human") => "B-H",
            (true, "NUbots") => "NUB",
            (true, "RoboÉireann") => "RE",
            (true, "Custom") => "EXT",
            _ => name,
        };
        if self.0[0] == self.0[1] {
            if compact {
                format!("{name} {}", team.wire_number())
            } else {
                format!("{name} {side}")
            }
        } else {
            name.to_owned()
        }
    }

    pub fn labels(self, compact: bool) -> [String; 2] {
        TeamId::ALL.map(|side| self.label(side, compact).to_uppercase())
    }
}

struct Inner {
    fixed_roster: bool,
    names: TeamNames,
    workers: Option<Arc<ObservationWorkers>>,
    parameters: std::sync::OnceLock<ParameterSource>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    runtime: Handle,
    configuration: Configuration,
    clock: Clock,
    recording_directory: std::path::PathBuf,
    referee: Option<crate::autoref::AutoRef>,
    network: Option<tokio::sync::Mutex<Network>>,
    jerseys: crate::network::Jerseys,
    members: Mutex<BTreeMap<RobotId, Member>>,
    selected: Mutex<RobotId>,
    twix_selection: watch::Sender<Option<RobotId>>,
    controller: Mutex<Option<crate::controller::Controller>>,
}
impl Team {
    pub fn new(
        runtime: &tokio::runtime::Runtime,
        configuration: Configuration,
        roster: Roster,
    ) -> Result<Self> {
        runtime.block_on(Self::new_cancellable(
            runtime.handle().clone(),
            configuration,
            Default::default(),
            roster,
        ))
    }

    pub fn names(&self) -> TeamNames {
        self.0.names
    }

    #[cfg(all(unix, feature = "external"))]
    pub(crate) fn stop_external(&self, failed: bool) -> Result<()> {
        // Finish every shutdown, even if a peer fails its Stop exchange.
        let players = self
            .members()
            .into_iter()
            .filter_map(|member| match member.io {
                Driver::Hulk { .. } => None,
                Driver::External(driver) => Some(async move {
                    driver
                        .shutdown(failed)
                        .await
                        .map_err(|e| eyre!("Stopping player {}: {e:#}", member.id))
                }),
            });
        self.runtime()
            .block_on(futures_util::future::join_all(players))
            .into_iter()
            .collect()
    }

    pub async fn new_cancellable(
        runtime: Handle,
        configuration: Configuration,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        roster: Roster,
    ) -> Result<Self> {
        // Startup joins threads that need a running I/O and timer driver.
        ensure!(
            runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread,
            "The simulator requires a multithreaded Tokio runtime"
        );
        ensure!(
            (1..=5).contains(&configuration.robot_count),
            "Choose one to five robots"
        );
        ensure!(
            configuration.opponent_count <= 5,
            "Choose zero to five opponents"
        );
        #[cfg(all(unix, feature = "external"))]
        let mut slots = roster.players;
        #[cfg(all(unix, feature = "external"))]
        for id in slots.keys() {
            ensure!(
                configuration.player_ids().any(|slot| slot == *id),
                "External player {id} is not in this match"
            );
        }
        let field = &configuration.field;
        field.validate().map_err(|error| eyre!(error))?;
        let clock = Clock::logical(Clock::wallclock().now());
        let recording_directory = crate::telemetry::session(&configuration, &clock)?;
        let mut referee = if configuration.referee == crate::RefereeMode::Automatic {
            Some(crate::autoref::AutoRef::new(&configuration, roster.names).await?)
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
        #[cfg(all(unix, feature = "external"))]
        let all_external =
            slots.len() == usize::from(configuration.robot_count + configuration.opponent_count);
        #[cfg(not(all(unix, feature = "external")))]
        let all_external = false;
        let parameters = std::sync::OnceLock::new();
        #[cfg(all(unix, feature = "external"))]
        if all_external {
            let fixed = SimulatorParameters::load(&configuration.paths, &configuration.location)?;
            parameters.get_or_init(|| ParameterSource::Fixed(fixed));
        }
        let team = Self(Arc::new(Inner {
            #[cfg(all(unix, feature = "external"))]
            fixed_roster: !slots.is_empty(),
            #[cfg(not(all(unix, feature = "external")))]
            fixed_roster: false,
            names: roster.names,
            workers: if all_external {
                None
            } else {
                Some(Arc::new(ObservationWorkers::new(4)?))
            },
            parameters,
            cancelled,
            runtime,
            clock,
            recording_directory,
            jerseys: network.jerseys.clone(),
            network: Some(tokio::sync::Mutex::new(network)),
            referee,
            members: Mutex::new(BTreeMap::new()),
            selected: Mutex::new(RobotId::FIRST),
            twix_selection: watch::Sender::new(None),
            controller: Mutex::new(None),
            configuration: configuration.clone(),
        }));
        // Initial players have fixed, distinct identities and a frozen shared clock.
        // Allocate network endpoints serially, then warm their independent stacks
        // concurrently. Dynamic additions still serialize allocation and startup.
        let mut initial = Vec::new();
        {
            let mut network = team.0.network.as_ref().unwrap().lock().await;
            for id in configuration.player_ids() {
                let pose = on_field_side(
                    spawn_pose(&field.dimensions, id.number - 1),
                    id.team.default_away(),
                );
                #[cfg(all(unix, feature = "external"))]
                if let Some(player) = slots.remove(&id) {
                    let endpoint = network.add_external(id).await?;
                    initial.push((id, pose, PlayerConnection::External(player, endpoint)));
                    continue;
                }
                let connection =
                    PlayerConnection::Hulk(Arc::new(network.add_robot(id.team).await?));
                initial.push((id, pose, connection));
            }
        }
        let failure = std::sync::OnceLock::new();
        std::thread::scope(|scope| {
            let mut workers = Vec::with_capacity(initial.len());
            for (id, pose, connection) in initial {
                let (team, failure) = (&team, &failure);
                workers.push(scope.spawn(move || {
                    let result = team
                        .runtime()
                        .block_on(team.add_connected(id, pose, connection));
                    if let Err(error) = result {
                        // Remember the cause before siblings can report cancellation.
                        let _ = failure.set(error);
                        team.cancel();
                    }
                }));
            }
            for worker in workers {
                if worker.join().is_err() {
                    let _ = failure.set(eyre!("Robot initialization panicked"));
                    team.cancel();
                }
            }
        });
        if let Some(error) = failure.into_inner() {
            return Err(error);
        }
        for member in team.0.members.lock().unwrap().values_mut() {
            // Members are ordered by team and player, independent of startup order.
            if let Some(hulk) = member.io.hulk() {
                team.0
                    .parameters
                    .get_or_init(|| ParameterSource::Live(hulk.parameters.clone()));
            }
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

    /// The single-player motion test has no match sockets, ROS-Z workers or recorder.
    #[cfg(all(unix, feature = "external"))]
    pub(crate) fn motion_test(
        runtime: Handle,
        configuration: Configuration,
        io: Arc<crate::external::ExternalDriver>,
    ) -> Self {
        let id = RobotId::FIRST;
        let member = Member {
            id,
            io: Driver::External(io),
            jerseys: Default::default(),
            entity: None,
            pose: spawn_pose(&configuration.field.dimensions, 0),
        };
        Self(Arc::new(Inner {
            fixed_roster: true,
            names: TeamNames::default(),
            runtime,
            configuration,
            clock: Clock::logical(ros_z::time::Time::zero()),
            members: Mutex::new(BTreeMap::from([(id, member)])),
            selected: Mutex::new(id),
            twix_selection: watch::Sender::new(None),
            controller: Mutex::new(None),
            workers: None,
            jerseys: Default::default(),
            network: None,
            referee: None,
            recording_directory: Default::default(),
            parameters: Default::default(),
            cancelled: Default::default(),
        }))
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
    pub fn ball_parameters(&self) -> BallParameters {
        self.simulator_parameters().ball
    }

    /// The first native slot supplies live match settings. An external-only
    /// lineup reads the same parameter layers without starting a ROS node.
    pub(crate) fn simulator_parameters(&self) -> SimulatorParameters {
        match self.0.parameters.get().expect("match initialized") {
            ParameterSource::Live(parameters) => parameters.snapshot().typed().clone(),
            #[cfg(all(unix, feature = "external"))]
            ParameterSource::Fixed(fixed) => fixed.as_ref().clone(),
        }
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
        // External players have body controls but no ROS-Z telemetry.
        if self
            .selected()
            .is_some_and(|member| member.io.hulk().is_some())
        {
            self.0.twix_selection.send_replace(Some(id));
        }
    }

    pub fn publish_selection(&self) -> Option<tokio_util::task::AbortOnDropHandle<()>> {
        // Reuse the first HULK player's connection, even if the home side is external.
        let (first, node) = self
            .members()
            .iter()
            .find_map(|member| Some((member.id, member.io.hulk()?.node().clone())))?;
        let mut selected = self.0.twix_selection.subscribe();
        let task = self.runtime().spawn(async move {
            let publisher = match node
                .publisher::<String>("/simulator/selected_namespace")
                .qos(crate::observations::retained_qos())
                .build()
                .await
            {
                Ok(publisher) => publisher,
                Err(error) => {
                    tracing::warn!("Failed to advertise simulator selection: {error}");
                    return;
                }
            };
            loop {
                let namespace = robot_namespace(selected.borrow_and_update().unwrap_or(first));
                if let Err(error) = publisher.publish(node.clock().now(), &namespace).await {
                    tracing::warn!("Failed to publish simulator selection: {error}");
                }
                if selected.changed().await.is_err() {
                    break;
                }
            }
        });
        Some(tokio_util::task::AbortOnDropHandle::new(task))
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
    pub fn can_add(&self) -> bool {
        !self.0.fixed_roster
    }

    pub async fn add(&self, side: TeamId, pose: Transform) -> Result<RobotId> {
        ensure!(
            !self.0.cancelled.load(std::sync::atomic::Ordering::Acquire),
            "Simulator stopped"
        );
        ensure!(self.can_add(), "This match has a fixed roster");
        // Serializes allocation and startup, including dynamic additions.
        let mut network = self
            .0
            .network
            .as_ref()
            .ok_or_else(|| eyre!("Cannot add players to a motion test"))?
            .lock()
            .await;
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
        self.add_connected(id, pose, PlayerConnection::Hulk(connection))
            .await?;
        if let Some(referee) = self.referee() {
            referee.engine.lock().unwrap().add_player(id);
        }
        Ok(id)
    }
    async fn add_connected(
        &self,
        id: RobotId,
        pose: Transform,
        connection: PlayerConnection,
    ) -> Result<RobotId> {
        let pose = self.starting_pose(id, pose);
        let io = match connection {
            #[cfg(all(unix, feature = "external"))]
            PlayerConnection::External(player, endpoint) => {
                let io = crate::external::ExternalDriver::join(
                    self.configuration(),
                    id,
                    player,
                    endpoint,
                    self.0.clock.clone(),
                )
                .await
                .map_err(|e| eyre!("Starting player {id}: {e:#}"))?;
                Driver::External(io)
            }
            PlayerConnection::Hulk(connection) => {
                let player = [
                    hsl_network_messages::PlayerNumber::One,
                    hsl_network_messages::PlayerNumber::Two,
                    hsl_network_messages::PlayerNumber::Three,
                    hsl_network_messages::PlayerNumber::Four,
                    hsl_network_messages::PlayerNumber::Five,
                ][usize::from(id.number - 1)];
                let io = HulkDriver::start(
                    self.0.configuration.clone(),
                    RobotSettings {
                        workers: self
                            .0
                            .workers
                            .clone()
                            .ok_or_else(|| eyre!("No HULK workers in a motion test"))?,
                        recording_directory: crate::telemetry::robot_directory(
                            &self.0.recording_directory,
                            &robot_namespace(id),
                        )?,
                        player,
                        id,
                        clock: self.0.clock.clone(),
                        ports: connection.ports,
                    },
                    pose,
                    &self.0.cancelled,
                )
                .await?;
                Driver::Hulk {
                    driver: io,
                    _network: connection,
                }
            }
        };
        let member = Member {
            id,
            io,
            jerseys: self.0.jerseys.clone(),
            entity: None,
            pose,
        };
        if let Some(controller) = self.0.controller.lock().unwrap().as_ref() {
            controller.add(id);
        }
        let mut members = self.0.members.lock().unwrap();
        member
            .io
            .synchronize_time(self.now())
            .inspect_err(|error| {
                if let Some(io) = member.io.hulk() {
                    io.report_startup_error(error);
                }
            })?;
        members.insert(id, member);
        Ok(id)
    }
}
/// Stable match side and ROS-Z namespace, independent of the selected software
/// and of which goal this side defends after halftime.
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
        let field = crate::FieldConfiguration::load(&crate::Paths::test(), "hsl_small")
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

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use crate::buttons::ButtonInput;
    use crate::{
        bevy_mujoco::{SharedPhysics, SimulationMode},
        simulation::PhysicsWorker,
    };
    use ros_z::prelude::*;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    fn wait(worker: &mut PhysicsWorker, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(error) = worker.poll() {
                panic!("physics worker failed: {error}");
            }
            if predicate() {
                break;
            }
            assert!(Instant::now() < deadline, "condition timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn validate_team_channels(runtime: &tokio::runtime::Runtime, members: &[Member]) {
        use hsl_network_messages::{HulkMessage, PlayerNumber, StateMessage};
        use types::messages::{IncomingMessage, OutgoingMessage};
        runtime.block_on(async {
            let mut readers = tokio::task::JoinSet::new();
            let mut publishers = Vec::new();
            for member in members {
                let node = member.hulk().node();
                let subscriber = node
                    .subscriber::<IncomingMessage>("filtered_message")
                    .build()
                    .await
                    .unwrap();
                let id = member.id;
                readers.spawn(async move {
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
                    let mut received = 0;
                    while let Ok(Ok(message)) =
                        tokio::time::timeout_at(deadline, subscriber.recv()).await
                    {
                        if let IncomingMessage::Hsl(HulkMessage::State(state)) = message
                            && state.head_yaw.abs() == 1.234
                        {
                            assert_ne!(
                                id.number, 1,
                                "production filter must discard its own player number"
                            );
                            assert_eq!(
                                state.head_yaw > 0.0,
                                id.team == TeamId::Hulks,
                                "cross-team message at {id}"
                            );
                            received += 1;
                        }
                    }
                    if id.number != 1 {
                        assert!(received > 0, "{id} missed teammate messages");
                    }
                });
                if id.number == 1 {
                    publishers.push((
                        id.team,
                        node.publisher::<OutgoingMessage>("outputs/message")
                            .build()
                            .await
                            .unwrap(),
                    ));
                }
            }
            for _ in 0..10 {
                for (side, publisher) in &publishers {
                    publisher
                        .publish(
                            ros_z::time::Clock::wallclock().now(),
                            &OutgoingMessage::Hsl(HulkMessage::State(StateMessage {
                                player_number: PlayerNumber::One,
                                head_yaw: if *side == TeamId::Hulks {
                                    1.234
                                } else {
                                    -1.234
                                },
                                pose: linear_algebra::Pose2::zero(),
                                ball_position: None,
                            })),
                        )
                        .await
                        .unwrap();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            while let Some(result) = readers.join_next().await {
                result.unwrap();
            }
        });
    }
    fn validate_game_controller(
        runtime: &tokio::runtime::Runtime,
        team: &Team,
        physics: &SharedPhysics,
        worker: &mut PhysicsWorker,
        exchange: &std::path::Path,
    ) {
        use types::{
            filtered_game_controller_state::FilteredGameControllerState,
            filtered_game_state::FilteredGameState, game_controller_state::GameControllerState,
        };
        let members = team.members();
        let observations = runtime.block_on(async {
            let mut observations = Vec::new();
            for member in &members {
                let node = member.hulk().node();
                let filtered = node
                    .subscriber::<FilteredGameControllerState>("filtered_game_controller_state")
                    .cache(1)
                    .build()
                    .await
                    .unwrap();
                let raw = node
                    .subscriber::<Option<GameControllerState>>("game_controller_state")
                    .cache(1)
                    .build()
                    .await
                    .unwrap();
                observations.push((filtered, raw));
            }
            observations
        });
        physics.lock().mode = SimulationMode::Running;
        let selfplay = members
            .iter()
            .any(|member| member.id.team == TeamId::Opponents);
        let mut stages = vec![
            ("ready", None),
            ("penalized", Some(TeamId::Hulks)),
            ("unpenalized", None),
        ];
        if selfplay {
            stages.extend([
                ("opponent_penalized", Some(TeamId::Opponents)),
                ("opponent_unpenalized", None),
            ]);
        }
        for (stage, penalized) in stages {
            wait(worker, || {
                observations
                    .iter()
                    .zip(&members)
                    .all(|((state, _), member)| {
                        state.get_latest().is_some_and(|state| {
                            state.game_state == FilteredGameState::Ready
                                && state.penalties[hsl_network_messages::PlayerNumber::Three]
                                    .is_some()
                                    == (penalized == Some(member.id.team))
                        })
                    })
            });
            if let Some(side) = penalized {
                wait(worker, || {
                    members.iter().all(|member| {
                        member.hulk().primary.get_latest().is_some_and(|state| {
                            (*state == types::primary_state::PrimaryState::Penalized)
                                == (member.id.team == side && member.id.number == 3)
                        })
                    })
                });
            }
            for (member, (_, raw)) in members.iter().zip(&observations) {
                let state = raw.get_latest().unwrap();
                let state = state.as_ref().as_ref().unwrap();
                assert_eq!(
                    state.global_field_side == types::field_dimensions::GlobalFieldSide::Away,
                    member.id.team == TeamId::Opponents
                );
                assert_eq!(
                    state.kicking_team,
                    Some(if member.id.team == TeamId::Hulks {
                        hsl_network_messages::Team::Hulks
                    } else {
                        hsl_network_messages::Team::Opponent
                    })
                );
            }
            std::fs::write(exchange.join(stage), "observed by all robots").unwrap();
        }
        wait(worker, || {
            observations.iter().all(|(state, _)| {
                state
                    .get_latest()
                    .is_some_and(|state| state.game_state == FilteredGameState::Set)
            })
        });
        for member in &members {
            member.io.whistle();
        }
        wait(worker, || {
            observations.iter().all(|(state, _)| {
                state.get_latest().is_some_and(|state| {
                    matches!(state.game_state, FilteredGameState::Playing { .. })
                })
            })
        });
        std::fs::write(exchange.join("whistle_in_set"), "observed").unwrap();
        wait(worker, || {
            observations.iter().all(|(_, state)| {
                state.get_latest().is_some_and(|state| {
                    state.as_ref().as_ref().is_some_and(|state| {
                        state.game_state == hsl_network_messages::GameState::Playing
                    })
                })
            })
        });
        wait(worker, || {
            TeamId::ALL
                .into_iter()
                .filter(|side| *side == TeamId::Hulks || selfplay)
                .all(|side| {
                    members
                        .iter()
                        .filter(|member| member.id.team == side)
                        .any(|member| {
                            matches!(
                                member.hulk().active_motion(),
                                types::motion_command::MotionCommand::Walk { .. }
                                    | types::motion_command::MotionCommand::WalkWithVelocity { .. }
                            )
                        })
                })
        });
        physics.lock().mode = SimulationMode::Paused;
        thread::sleep(Duration::from_millis(50));
        let frozen = team.now();
        let remaining = observations[0]
            .1
            .get_latest()
            .unwrap()
            .as_ref()
            .as_ref()
            .unwrap()
            .remaining_time_in_half;
        wait(worker, || {
            observations.iter().all(|(_, state)| {
                state.get_latest().is_some_and(|state| {
                    state.as_ref().as_ref().is_some_and(|state| {
                        remaining.saturating_sub(state.remaining_time_in_half)
                            >= Duration::from_secs(2)
                    })
                })
            })
        });
        assert_eq!(team.now(), frozen);
        std::fs::write(exchange.join("paused_clock"), "observed").unwrap();
        wait(worker, || exchange.join("returns_paused").exists());
        physics.lock().mode = SimulationMode::Running;
        wait(worker, || exchange.join("returns_resumed").exists());
    }

    #[test]
    #[ignore = "requires MuJoCo, motion models and ONNX Runtime"]
    fn bench_positions_survive_join_reset_and_halftime() {
        use crate::autoref::calls::Call;
        use game_controller_core::types::{PenaltyCall, State};

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut configuration = crate::setup::Settings::default()
            .configuration(&crate::Paths::test(), None)
            .unwrap();
        configuration.competition.advanced = false;
        configuration.robot_count = 4;
        let dimensions = configuration.field.dimensions;
        let edge = dimensions.width / 2.0 + dimensions.border_strip_width;
        let team = Team::new(&runtime, configuration, Default::default()).unwrap();
        let (mut app, physics) = crate::headless::scene(&team, true);
        physics.lock().mode = SimulationMode::Paused;
        let mut worker = PhysicsWorker::start_team(physics.clone(), team.clone());
        let entity = |number: usize| team.members()[number - 1].entity.unwrap();
        let position = |number| {
            physics
                .lock()
                .object_pose(entity(number))
                .unwrap()
                .translation
        };
        let engine = &team.referee().unwrap().engine;
        wait(&mut worker, || {
            engine.lock().unwrap().core.get_game(false).state == State::Ready
        });
        assert!(position(4).z < -edge);
        assert_eq!(position(3).z, dimensions.width / 2.0);

        runtime
            .block_on(team.add(TeamId::Hulks, spawn_pose(&dimensions, 4)))
            .unwrap();
        let packet = engine.lock().unwrap().control_packet(0);
        assert_eq!(packet[6], 3);
        assert_eq!(packet[18 + 10 + 3 * 4], 13); // Still on the bench.
        crate::headless::bind_scene(&mut app, &team);
        wait(&mut worker, || physics.lock().object_epoch(entity(5)) > 0);
        assert!(position(5).z < -edge);
        assert!(position(4).distance(position(5)) >= 0.8);

        // Reset while paused, before the penalty handler has moved H1.
        engine
            .lock()
            .unwrap()
            .call(Call::Penalize(RobotId::FIRST, PenaltyCall::SendOff))
            .unwrap();
        physics
            .lock()
            .ground_object(entity(4), Transform::default())
            .unwrap();
        for number in [1, 4] {
            worker.reset_robot(team.members()[number - 1].id);
            wait(&mut worker, || position(number).z < -edge);
        }
        {
            let mut engine = engine.lock().unwrap();
            engine.call(Call::FinishHalf).unwrap();
            engine.call(Call::SecondHalf).unwrap();
            // The slot chosen before a player's warm-up can belong to the previous half.
            let slot = spawn_pose(&dimensions, 2);
            let player = RobotId {
                number: 3,
                ..RobotId::FIRST
            };
            let second_half = engine.starting_pose(player, slot);
            assert!(second_half.translation.x > 0.0);
            assert_eq!(engine.starting_pose(player, second_half), second_half);
        }
        physics.lock().mode = SimulationMode::Running;
        wait(&mut worker, || position(3).x > 0.0);
        for number in [1, 4, 5] {
            let p = position(number);
            assert!(p.x > 0.0 && p.z > edge, "H{number} at {p:?}");
        }
        drop(worker);
        drop(app);
        drop(team);
        assert!(crate::finish_recordings().is_empty());
    }

    #[test]
    #[ignore = "requires motion models, ONNX Runtime and GameController ports"]
    fn five_players_dynamic_spawn_namespaces_and_shared_time() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let router = runtime
            .block_on(crate::robotics::test_router().build())
            .unwrap();
        let endpoint =
            runtime.block_on(async { router.session().info().locators().await[0].to_string() });
        let paths = crate::Paths::test();
        let profile = std::env::var("SIMULATOR_TEST_PROFILE")
            .ok()
            .map(|name| serde_json::from_value(serde_json::Value::String(name)).unwrap())
            .unwrap_or(crate::Profile::MotionBehavior);
        let configuration = Configuration {
            referee: crate::RefereeMode::External,
            competition: crate::Competition::default(),
            field: crate::FieldConfiguration::load(&paths, "incheon_small").unwrap(),
            paths,
            router: Some(endpoint),
            location: "incheon_small".into(),
            opponent_count: std::env::var("SIMULATOR_TEST_OPPONENTS")
                .ok()
                .map(|n| n.parse().unwrap())
                .unwrap_or(0),
            robot_count: std::env::var("SIMULATOR_TEST_ROBOTS")
                .ok()
                .map(|n| n.parse().unwrap())
                .unwrap_or(2),
            profile,
            mcap_enabled: std::env::var("SIMULATOR_TEST_MCAP_ENABLED")
                .ok()
                .map(|enabled| enabled.parse::<bool>().unwrap()),
        };
        let mcap_enabled = configuration.mcap_enabled;
        let team = Team::new(&runtime, configuration, Default::default()).unwrap();
        for member in team.members() {
            let control = member.hulk().actuator_control();
            assert_eq!(
                control.mode,
                booster::RobotMode::Custom,
                "{} reached Initial without completing the SDK Prepare phase",
                member.id
            );
            let command = control
                .command
                .expect("startup must deliver a joint command");
            assert!(
                command.motor_commands[10..]
                    .iter()
                    .all(|motor| motor.kp > 0.0),
                "{} has no active leg support at startup",
                member.id
            );
        }
        let (mut app, physics) =
            crate::headless::scene(&team, std::env::var_os("HSL_EXCHANGE").is_some());
        physics.lock().mode = SimulationMode::Paused;
        let mut worker = PhysicsWorker::start_team(physics.clone(), team.clone());
        wait(&mut worker, || {
            team.members().iter().all(|member| member.entity.is_some())
        });
        let first = team.members()[0].entity.unwrap();
        thread::sleep(Duration::from_millis(100));
        let initial_pose = physics.lock().object_pose(first).unwrap();
        let time = team.now();
        let add_while_running = std::env::var_os("SIMULATOR_TEST_ADD_RUNNING").is_some();
        if add_while_running {
            physics.lock().mode = SimulationMode::Running;
        }
        let selfplay = team.configuration().opponent_count > 0;
        for side in TeamId::ALL {
            if side == TeamId::Opponents && !selfplay {
                continue;
            }
            let count = team
                .members()
                .iter()
                .filter(|member| member.id.team == side)
                .count() as u8;
            for number in count + 1..=5 {
                let occupied = {
                    let world = physics.lock();
                    world
                        .robots
                        .iter()
                        .filter_map(|id| world.object_pose(*id))
                        .collect::<Vec<_>>()
                };
                let pose = vacant_spawn(
                    &team.members()[0].hulk().field_dimensions,
                    &occupied,
                    team.away(side),
                )
                .unwrap();
                assert_eq!(
                    runtime.block_on(team.add(side, pose)).unwrap().number,
                    number
                );
                crate::headless::bind_scene(&mut app, &team);
                thread::sleep(Duration::from_millis(100));
                wait(&mut worker, || {
                    team.members().iter().all(|member| member.entity.is_some())
                });
                if !add_while_running {
                    assert_eq!(
                        team.now(),
                        time,
                        "Adding a robot must not advance a paused simulation"
                    );
                    assert!(
                        physics
                            .lock()
                            .object_pose(first)
                            .unwrap()
                            .translation
                            .distance(initial_pose.translation)
                            < 1e-6
                    );
                }
            }
            assert!(
                runtime
                    .block_on(team.add(side, Transform::default()))
                    .is_err()
            );
        }
        let members = team.members();
        let recording_directories: Vec<_> = members
            .iter()
            .map(|member| {
                if let Some(enabled) = mcap_enabled {
                    assert_eq!(member.hulk().mcap_enabled(), enabled, "{}", member.id);
                }
                member.hulk().recording_status().unwrap().0.to_owned()
            })
            .collect();
        let ids = runtime.block_on(async {
            let mut ids = Vec::new();
            for member in &members {
                let node = member.hulk().node();
                let player = node
                    .subscriber::<hsl_network_messages::PlayerNumber>("player_number")
                    .qos(QosProfile {
                        durability: ros_z::qos::QosDurability::TransientLocal,
                        ..Default::default()
                    })
                    .build()
                    .await
                    .unwrap();
                let player = tokio::time::timeout(Duration::from_secs(3), player.recv())
                    .await
                    .unwrap()
                    .unwrap();
                ids.push(player.to_string());
            }
            ids
        });
        let expected: Vec<_> = (0..if selfplay { 2 } else { 1 })
            .flat_map(|_| (1..=5).map(|number| number.to_string()))
            .collect();
        assert_eq!(ids, expected);
        for member in &members {
            assert_eq!(robot_id(&robot_namespace(member.id)), Some(member.id));
            assert_eq!(member.pose.translation.x > 0.0, member.io.away());
        }
        validate_team_channels(&runtime, &members);
        if let Ok(exchange) = std::env::var("HSL_EXCHANGE") {
            validate_game_controller(
                &runtime,
                &team,
                &physics,
                &mut worker,
                std::path::Path::new(&exchange),
            );
        } else {
            for member in &members {
                assert_eq!(member.hulk().now(), team.now());
                assert_eq!(
                    *member.hulk().primary.get_latest().unwrap(),
                    types::primary_state::PrimaryState::Initial,
                    "player {}: {}",
                    member.id,
                    member.hulk().status()
                );
                assert_eq!(member.hulk().field_dimensions.length, 8.95);
            }
            // Observe the same pair of topics as the Twix map before the clock stops.
            let estimates = runtime.block_on(async {
                use coordinate_systems::{Field, Ground, Robot};
                use linear_algebra::{Isometry2, Isometry3};
                use types::localization::LocalizationEstimate;
                let mut caches = Vec::new();
                for member in &members {
                    let node = member.hulk().node();
                    caches.push((
                        node.subscriber::<LocalizationEstimate>("localization/estimate")
                            .cache(1)
                            .build()
                            .await
                            .unwrap(),
                        node.subscriber::<Option<Isometry3<Robot, Ground>>>("robot_to_ground")
                            .cache(128)
                            .build()
                            .await
                            .unwrap(),
                        node.subscriber::<Isometry2<Ground, Field>>("ground_truth/ground_to_field")
                            .cache(1)
                            .build()
                            .await
                            .unwrap(),
                    ));
                }
                caches
            });
            if profile.localization() {
                physics.lock().mode = SimulationMode::Running;
                wait(&mut worker, || {
                    estimates.iter().all(|(estimate, _, truth)| {
                        estimate
                            .get_latest()
                            .is_some_and(|estimate| estimate.robot_to_field.is_some())
                            && truth.get_latest().is_some()
                    })
                });
                for (index, (estimate, _, truth)) in estimates.iter().enumerate() {
                    let estimate = estimate.get_latest().unwrap();
                    let actual = estimate
                        .robot_to_field
                        .unwrap()
                        .pose
                        .inner
                        .cast::<f32>()
                        .translation
                        .vector;
                    let truth = truth.get_latest().unwrap();
                    let expected = truth.inner.translation.vector;
                    assert!(
                        (actual.x - expected.x).hypot(actual.y - expected.y) < 0.3,
                        "Player {} localization: {actual:?} vs {expected:?}",
                        index + 1
                    );
                }
            }
            eprintln!(
                "{} {profile:?} players ready; running additions: {add_while_running}",
                members.len()
            );
            let standing_since = team.now();
            physics.lock().mode = SimulationMode::Running;
            wait(&mut worker, || {
                let world = physics.lock();
                for member in &members {
                    let pose = world.object_pose(member.entity.unwrap()).unwrap();
                    assert!(
                        pose.translation.y > 0.4 && (pose.rotation * Vec3::Y).dot(Vec3::Y) > 0.5,
                        "{} fell immediately after startup: {pose:?}",
                        member.id
                    );
                }
                team.now().duration_since(standing_since) >= Duration::from_secs(2)
            });
            // Switch players after the EKF has had time to acquire the field.
            // New subscribers get no sensor samples until the physics clock advances.
            physics.lock().mode = SimulationMode::Paused;
            let paused = team.now();
            let _selection = team.publish_selection();
            let selection = runtime.block_on(async {
                router
                    .create_node("observer")
                    .build()
                    .await
                    .unwrap()
                    .subscriber::<String>("/simulator/selected_namespace")
                    .qos(crate::observations::retained_qos())
                    .cache(1)
                    .build()
                    .await
                    .unwrap()
            });
            wait(&mut worker, || {
                selection.get_latest().as_deref() == Some(&robot_namespace(RobotId::FIRST))
            });
            for (member, (estimate, ground, _)) in members.iter().zip(&estimates) {
                use types::localization::{project_ground_to_field, robot_to_ground_at};
                team.select(member.id);
                assert_eq!(team.selected().unwrap().id, member.id);
                let expected = robot_namespace(member.id);
                wait(&mut worker, || {
                    selection.get_latest().as_deref() == Some(&expected)
                });
                let pose = || {
                    let estimate = estimate.get_latest()?;
                    let transform = robot_to_ground_at(ground, estimate.time)?;
                    Some(project_ground_to_field(
                        estimate.robot_to_field.as_ref()?.pose,
                        transform,
                    ))
                };
                wait(&mut worker, || pose().is_some());
                let pose = pose().unwrap();
                let spawn = on_field_side(member.pose, member.io.away()).translation;
                let position = pose.inner.translation.vector;
                assert!(
                    (position.x - spawn.x).hypot(position.y + spawn.z) < 0.3,
                    "{}",
                    member.id
                );
            }
            team.select(RobotId::FIRST);
            assert_eq!(team.now(), paused);
            physics.lock().mode = SimulationMode::Running;
            members[0]
                .io
                .button_event(0, booster::ButtonEventType::PressDown)
                .unwrap();
            members[0]
                .io
                .button_event(0, booster::ButtonEventType::PressUp)
                .unwrap();
            physics.lock().mode = SimulationMode::Running;
            wait(&mut worker, || {
                members[0]
                    .hulk()
                    .primary
                    .get_latest()
                    .is_some_and(|state| *state == types::primary_state::PrimaryState::Damping)
                    && team.now().duration_since(time) >= Duration::from_secs(1)
            });
            assert_eq!(
                *members[0].hulk().primary.get_latest().unwrap(),
                types::primary_state::PrimaryState::Damping
            );
            for member in &members[1..] {
                assert_eq!(
                    *member.hulk().primary.get_latest().unwrap(),
                    types::primary_state::PrimaryState::Initial,
                    "player {}: {}",
                    member.id,
                    member.hulk().status()
                );
            }
            // Let the unpowered player fall before resetting it during live simulation.
            wait(&mut worker, || {
                physics.lock().object_pose(first).unwrap().translation.y < 0.3
            });
            worker.reset_robot(members[0].id);
            wait(&mut worker, || {
                members[0]
                    .hulk()
                    .primary
                    .get_latest()
                    .is_some_and(|p| *p == types::primary_state::PrimaryState::Initial)
                    && members[0].hulk().actuator_control().supports_standing()
            });
            let restarted = team.now();
            wait(&mut worker, || {
                team.now().duration_since(restarted) >= Duration::from_secs(1)
            });
            let pose = physics.lock().object_pose(first).unwrap();
            assert!(
                pose.translation.distance(initial_pose.translation) < 0.1,
                "reset pose {pose:?} vs {initial_pose:?}"
            );
        }
        physics.lock().mode = SimulationMode::Paused;
        thread::sleep(Duration::from_millis(50));
        let paused = team.now();
        thread::sleep(Duration::from_millis(150));
        assert_eq!(team.now(), paused);
        for member in &members {
            assert_eq!(member.hulk().now(), paused);
        }
        drop(worker);
        drop(members);
        drop(team);
        drop(app);
        let errors = crate::finish_recordings();
        assert!(errors.is_empty(), "{errors:?}");
        for directory in recording_directories {
            if let Some(enabled) = mcap_enabled {
                assert_eq!(directory.join("recording.mcap").exists(), enabled);
                let finished: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(directory.join("finished.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(finished["mcap_enabled"], enabled);
            }
        }
        router.shutdown().unwrap();
        std::net::UdpSocket::bind("0.0.0.0:3838").unwrap();
    }
}
