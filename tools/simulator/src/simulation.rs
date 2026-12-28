//! Physics and sensor publication run independently of the window and render loop.
use crate::{
    bevy_mujoco::{MujocoWorld, SharedPhysics, SimulationMode},
    robot_io::{GroundContacts, RobotBinding},
    robotics::Robotics,
    scene::{robot, visual::ObjectVisualAssets},
    team::{Member, Team},
};
use bevy::prelude::*;
use rayon::prelude::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Component)]
pub struct ControlledRobot;

pub struct MotionSimulationPlugin;
impl Plugin for MotionSimulationPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(PreUpdate, spawn_robot.run_if(resource_exists::<Team>))
            .add_systems(crate::MatchStart, spawn_match_ball)
            .add_systems(
                Update,
                dress_robots.run_if(resource_exists::<crate::team::Team>),
            );
    }
}
fn spawn_match_ball(
    mut commands: Commands,
    assets: Res<ObjectVisualAssets>,
    team: Res<crate::team::Team>,
) {
    if team.referee().is_some() {
        crate::scene::ball::spawn(&mut commands, &assets.ball, Transform::default());
    }
}
fn spawn_robot(
    mut commands: Commands,
    assets: Res<ObjectVisualAssets>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    team: Res<crate::team::Team>,
) {
    for member in team.members() {
        if member.entity.is_some() {
            continue;
        }
        let robot = robot::spawn(
            &mut commands,
            &assets.robot,
            &team.configuration().paths,
            materials.add(StandardMaterial {
                perceptual_roughness: 0.6,
                ..default()
            }),
            member.pose,
        );
        commands.entity(robot).insert(ControlledRobot);
        team.bind(member.id, robot);
    }
}

/// Robots wear the jersey color that the GameController assigned to them.
fn dress_robots(
    robots: Query<(Entity, &robot::Jersey)>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    team: Res<Team>,
) {
    for member in team.members() {
        let Some((_, jersey)) = member.entity.and_then(|entity| robots.get(entity).ok()) else {
            continue;
        };
        let [r, g, b, _] = crate::theme::jersey_color(&member).to_array();
        let color = Color::srgb_u8(r, g, b);
        if materials
            .get(&jersey.0)
            .is_some_and(|material| material.base_color != color)
            && let Some(mut material) = materials.get_mut(&jersey.0)
        {
            material.base_color = color;
        }
    }
}

// Reserve control time before the shared timeline so a new robot can initialize
// without advancing an existing match or rewinding its own timers at handover.
// Before joint control is acquired, each logical step is followed by at least
// the same wall delay. This reserve covers the whole acquisition deadline.
const STARTUP_STEP: Duration = Duration::from_millis(2);
const BEHAVIOR_PERIOD: Duration = Duration::from_millis(20);
pub(crate) const STARTUP_WARMUP: Duration = crate::buttons::STARTUP_TIMEOUT;

/// Run the real Damping -> Prepare -> Initial control path against a held pose,
/// then catch up to the shared clock before adding this robot to the scene.
pub(crate) fn bootstrap(
    io: &Robotics,
    paths: &crate::Paths,
    pose: Transform,
    clock: &ros_z::time::Clock,
    cancelled: &AtomicBool,
) -> color_eyre::Result<()> {
    thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut app = App::new();
                app.add_plugins((MinimalPlugins, crate::bevy_mujoco::MujocoWorldPlugin));
                let entity = app
                    .world_mut()
                    .spawn((robot::mjcf_object(paths), Transform::default()))
                    .id();
                app.update();
                let physics = app.world().resource::<SharedPhysics>().clone();
                if let Some(error) = physics.take_edit_error() {
                    return Err(color_eyre::eyre::eyre!(error));
                }
                let observation = {
                    let mut world = physics.lock();
                    let binding =
                        RobotBinding::new(world.data(), &format!("object_{}_", entity.to_bits()))?;
                    binding.reset_joints(world.data_mut());
                    // Match the exact initial orientation to avoid an IMU jump at handover.
                    world
                        .ground_object(entity, pose)
                        .map_err(|error| color_eyre::eyre::eyre!(error))?;
                    let mut observation = binding.observe(world.data());
                    observation.stationary();
                    observation
                };
                let mut startup = crate::buttons::Startup::default();
                // This observer is only needed during warm-up. A completed
                // command cycle acknowledges each clock step before catch-up.
                let commands = io.startup_commands()?;
                let mut last_sample = None;
                let deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    color_eyre::eyre::ensure!(
                        !cancelled.load(Ordering::Acquire),
                        "Robot startup cancelled"
                    );
                    color_eyre::eyre::ensure!(
                        Instant::now() < deadline,
                        "Robot startup timed out: {}",
                        io.status()
                    );
                    if let Some(error) = io.poll() {
                        return Err(color_eyre::eyre::eyre!(error));
                    }
                    let current = io.now();
                    // Do not flood the node queues with identical samples while
                    // waiting for an actuator command at a frozen timestamp.
                    if last_sample != Some(current) {
                        io.publish_observation(&observation, current)?;
                        last_sample = Some(current);
                    }
                    let initialized = io.inference.get_latest().is_some_and(|status| {
                        matches!(status.state, motion_inference::node::State::Initialized)
                    });
                    let complete = initialized
                        && startup
                            .advance(io)
                            .map_err(|error| color_eyre::eyre::eyre!(error))?;
                    // Motion can keep emitting fresh actuator packets from an old
                    // behavior command. Give both loops time to catch up before
                    // advancing the private clock by another policy cycle.
                    let behavior_current = io
                        .last_motion_command_time()
                        .is_some_and(|stamp| current.duration_since(stamp) <= BEHAVIOR_PERIOD);
                    let command_current = behavior_current
                        && commands
                            .latest_stamp()
                            .is_some_and(|stamp| stamp >= current);
                    let target = clock.now();
                    if complete && command_current && current == target {
                        break;
                    }
                    if initialized && current < target && (!complete || command_current) {
                        // After handover, catch up in policy-sized steps, keeping
                        // sensor and command ages below their production limits.
                        let period = if complete {
                            BEHAVIOR_PERIOD
                        } else {
                            STARTUP_STEP
                        };
                        io.advance_time(period.min(target.duration_since(current)))?;
                    }
                    thread::sleep(if complete {
                        Duration::from_millis(1)
                    } else {
                        STARTUP_STEP
                    });
                }
                Ok(())
            })
            .join()
            .map_err(|_| color_eyre::eyre::eyre!("Robot initialization panicked"))?
    })
}

/// Playback changes wall pacing, never the physics timestep or robotics time per step.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Speed {
    Quarter,
    Half,
    #[default]
    Normal,
    Double,
    Quadruple,
    Octuple,
    Sixteenfold,
}
impl Speed {
    pub const ALL: [Self; 7] = [
        Self::Quarter,
        Self::Half,
        Self::Normal,
        Self::Double,
        Self::Quadruple,
        Self::Octuple,
        Self::Sixteenfold,
    ];
    pub fn factor(self) -> f64 {
        match self {
            Self::Quarter => 0.25,
            Self::Half => 0.5,
            Self::Normal => 1.0,
            Self::Double => 2.0,
            Self::Quadruple => 4.0,
            Self::Octuple => 8.0,
            Self::Sixteenfold => 16.0,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Quarter => "¼×",
            Self::Half => "½×",
            Self::Normal => "1×",
            Self::Double => "2×",
            Self::Quadruple => "4×",
            Self::Octuple => "8×",
            Self::Sixteenfold => "16×",
        }
    }
}
struct Playback {
    speed: AtomicU8,
    actual: AtomicU32,
}
impl Default for Playback {
    fn default() -> Self {
        Self {
            speed: AtomicU8::new(Speed::Normal as u8),
            actual: AtomicU32::new(0),
        }
    }
}
impl Playback {
    fn speed(&self) -> Speed {
        Speed::ALL[self.speed.load(Ordering::Relaxed) as usize]
    }
}
struct Pacing {
    deadline: Option<(Instant, Duration)>,
    measured_at: Instant,
    simulated: Duration,
}
impl Pacing {
    fn new() -> Self {
        Self {
            deadline: None,
            measured_at: Instant::now(),
            simulated: Duration::ZERO,
        }
    }

    fn delay(
        &mut self,
        started: Instant,
        now: Instant,
        step: Duration,
        speed: Option<Speed>,
    ) -> Duration {
        let Some(speed) = speed else {
            self.deadline = None;
            return (started + step).saturating_duration_since(now);
        };
        let interval = step.div_f64(speed.factor());
        // A suspension starts a fresh schedule. For ordinary overruns keep up to
        // eight ticks of lag, even if a single camera frame took longer than that.
        const STALL: Duration = Duration::from_millis(250);
        let base = match self.deadline {
            Some((last, previous))
                if previous == interval && started.saturating_duration_since(last) < STALL =>
            {
                last
            }
            _ => started,
        };
        let next = base + interval;
        let lag = now.saturating_duration_since(next);
        self.deadline = (lag < STALL).then(|| (next + lag.saturating_sub(interval * 8), interval));
        next.saturating_duration_since(now)
    }

    fn finish(&mut self, started: Instant, step: Duration, advanced: bool, playback: &Playback) {
        if advanced {
            self.simulated += step;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(self.measured_at);
        if elapsed >= Duration::from_millis(500) {
            let actual = self.simulated.as_secs_f32() / elapsed.as_secs_f32();
            playback.actual.store(actual.to_bits(), Ordering::Relaxed);
            self.measured_at = now;
            self.simulated = Duration::ZERO;
        }
        let delay = self.delay(started, now, step, advanced.then(|| playback.speed()));
        if !delay.is_zero() {
            thread::sleep(delay);
        }
    }
}

// At most one sample per robot may be in flight. Publication overlaps the next
// physics tick, with a barrier before camera frames and before the next sample.
// Custom controls require a fresh actuator packet before each physics tick.
struct SensorPublication {
    io: Robotics,
    observation: crate::robot_io::Observation,
    time: ros_z::time::Time,
    completed: std::sync::mpsc::SyncSender<Result<(), String>>,
}

struct ObservationWorkers {
    sender: Option<crossbeam_channel::Sender<SensorPublication>>,
    workers: Vec<thread::JoinHandle<()>>,
}
impl ObservationWorkers {
    fn new(count: usize) -> Result<Self, String> {
        // Every robot has at most one sample in flight, with at most ten robots.
        let (sender, receiver) = crossbeam_channel::bounded::<SensorPublication>(10);
        let mut pool = Self {
            sender: Some(sender),
            workers: Vec::new(),
        };
        for index in 0..count {
            let receiver = receiver.clone();
            let worker = thread::Builder::new()
                .name(format!("simulator-pub-{index}"))
                .spawn(move || {
                    while let Ok(sample) = receiver.recv() {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            sample
                                .io
                                .publish_observation(&sample.observation, sample.time)
                                .map_err(|e| format!("Sensor publication: {e:#}"))
                        }))
                        .unwrap_or_else(|_| Err("Sensor worker panicked".into()));
                        let _ = sample.completed.send(result);
                    }
                })
                .map_err(|e| format!("Sensor worker: {e}"))?;
            pool.workers.push(worker);
        }
        Ok(pool)
    }
}
impl Drop for ObservationWorkers {
    fn drop(&mut self) {
        self.sender.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}
struct ObservationPublisher {
    sender: crossbeam_channel::Sender<SensorPublication>,
    io: Robotics,
    completed: std::sync::mpsc::SyncSender<Result<(), String>>,
    completion: std::sync::mpsc::Receiver<Result<(), String>>,
    pending: bool,
}
impl ObservationPublisher {
    fn new(io: Robotics, pool: &ObservationWorkers) -> Self {
        let (completed, completion) = std::sync::mpsc::sync_channel(1);
        Self {
            sender: pool.sender.as_ref().unwrap().clone(),
            io,
            completed,
            completion,
            pending: false,
        }
    }
    fn send(
        &mut self,
        observation: crate::robot_io::Observation,
        time: ros_z::time::Time,
    ) -> Result<(), String> {
        if self.pending {
            return Err("Previous sensor publication has not completed".into());
        }
        self.sender
            .send(SensorPublication {
                io: self.io.clone(),
                observation,
                time,
                completed: self.completed.clone(),
            })
            .map_err(|_| "Sensor workers stopped".to_owned())?;
        self.pending = true;
        Ok(())
    }
    fn finish(&mut self) -> Result<(), String> {
        if !self.pending {
            return Ok(());
        }
        let result = self
            .completion
            .recv()
            .map_err(|_| "Sensor worker stopped".to_owned())?;
        self.pending = false;
        result
    }
}
impl Drop for ObservationPublisher {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

pub(crate) struct RobotState {
    binding: RobotBinding,
    controller: crate::simulated_sdk::Controller,
    command_sequence: u64,
    publisher: ObservationPublisher,
    startup: Option<crate::buttons::Startup>,
}

impl RobotState {
    fn reset(
        &mut self,
        world: &mut MujocoWorld,
        member: &Member,
        team: &Team,
    ) -> Result<(), String> {
        let slot = crate::team::on_field_side(
            member.pose,
            (member.pose.translation.x > 0.0) != member.io.away(),
        );
        self.reset_at(world, member, team.starting_pose(member.id, slot))
    }

    pub(crate) fn starting(&self) -> bool {
        self.startup.is_some()
    }

    pub(crate) fn place(
        &self,
        world: &mut MujocoWorld,
        entity: Entity,
        pose: Transform,
    ) -> Result<(), String> {
        self.binding.reset_joints(world.data_mut());
        world.ground_object(entity, pose)
    }

    pub(crate) fn reset_at(
        &mut self,
        world: &mut MujocoWorld,
        member: &Member,
        pose: Transform,
    ) -> Result<(), String> {
        self.place(world, member.entity.unwrap(), pose)?;
        self.controller = Default::default();
        self.startup = Some(crate::buttons::Startup::reset(&member.io)?);
        Ok(())
    }
}

pub(crate) type RobotStates = std::collections::BTreeMap<crate::RobotId, RobotState>;

/// A model rebuild invalidates MuJoCo indices. Preserve the running controllers and
/// only initialize joints for players joining this world for the first time.
fn rebind(
    world: &mut MujocoWorld,
    team: &Team,
    members: &[Member],
    states: &mut RobotStates,
    pool: &ObservationWorkers,
) -> Result<(), String> {
    let mut previous = std::mem::take(states);
    for member in members {
        let Some(entity) = member
            .entity
            .filter(|&entity| world.contains_object(entity))
        else {
            continue;
        };
        let binding = RobotBinding::new(world.data(), &format!("object_{}_", entity.to_bits()))
            .map_err(|error| format!("Player {} binding: {error:#}", member.id))?;
        let state = match previous.remove(&member.id) {
            Some(state) => RobotState { binding, ..state },
            None => {
                binding.reset_joints(world.data_mut());
                // The referee can switch sides during a joining robot's warm-up.
                world.ground_object(entity, team.starting_pose(member.id, member.pose))?;
                RobotState {
                    binding,
                    controller: Default::default(),
                    command_sequence: 0,
                    startup: None,
                    publisher: ObservationPublisher::new(member.io.clone(), pool),
                }
            }
        };
        states.insert(member.id, state);
    }
    Ok(())
}

type Sample = (
    crate::RobotId,
    Robotics,
    crate::robot_io::Observation,
    ros_z::time::Time,
    Option<crate::observations::Frame>,
);

#[derive(Default)]
struct Sensors {
    contacts: GroundContacts,
    last_frame: Option<ros_z::time::Time>,
    sequence: u64,
    observations: Vec<(usize, crate::robot_io::Observation)>,
    robot_targets: Vec<(crate::RobotId, crate::observations::RobotTarget)>,
    samples: Vec<Sample>,
}

impl Sensors {
    fn capture(
        &mut self,
        world: &MujocoWorld,
        members: &[Member],
        states: &RobotStates,
        team: &Team,
        cameras: &rayon::ThreadPool,
        force_frame: bool,
    ) {
        let time = team.now();
        let running = world.mode == SimulationMode::Running;
        self.contacts.update(world.data());
        self.observations
            .extend(members.iter().enumerate().filter_map(|(index, member)| {
                let mut observation = states
                    .get(&member.id)?
                    .binding
                    .observe_with_contacts(world.data(), &self.contacts);
                if !running {
                    observation.stationary();
                }
                Some((index, observation))
            }));
        let frame_due = force_frame
            || self
                .last_frame
                .is_none_or(|last| time.duration_since(last) >= Duration::from_millis(33));
        if frame_due {
            self.sequence += 1;
            self.last_frame = Some(time);
            self.robot_targets.clear();
            self.robot_targets
                .extend(self.observations.iter().map(|(index, observation)| {
                    (
                        members[*index].id,
                        crate::observations::RobotTarget::new(observation),
                    )
                }));
        }
        let balls = if frame_due {
            crate::observations::balls(world)
        } else {
            Vec::new()
        };
        let make_sample = |(index, observation): (usize, crate::robot_io::Observation)| {
            let member = &members[index];
            let frame = if frame_due {
                let others = self
                    .robot_targets
                    .iter()
                    .filter(|(id, _)| *id != member.id)
                    .map(|(_, target)| *target)
                    .collect::<Vec<_>>();
                let field = member.io.field_dimensions;
                let detections = member.io.needs_detections().then(|| {
                    crate::observations::detect_scene(
                        world.data(),
                        &observation,
                        &balls,
                        &field,
                        &others,
                        team.configuration().field.goal_height,
                    )
                });
                Some(crate::observations::Frame {
                    time,
                    sequence: self.sequence,
                    epoch: world.object_epoch(member.entity.unwrap()),
                    sample: observation.clone(),
                    balls: balls.clone(),
                    robots: others,
                    detections,
                    field,
                })
            } else {
                None
            };
            (member.id, member.io.clone(), observation, time, frame)
        };
        if frame_due && self.observations.len() >= 4 {
            cameras.install(|| {
                self.observations
                    .par_drain(..)
                    .map(make_sample)
                    .collect_into_vec(&mut self.samples)
            });
        } else {
            self.samples
                .extend(self.observations.drain(..).map(make_sample));
        }
    }
}

// Camera inputs must follow their corresponding body inputs.
fn finish_publications(
    states: &mut RobotStates,
    frames: &mut Vec<(Robotics, crate::observations::Frame)>,
) -> Result<(), String> {
    for state in states.values_mut() {
        state.publisher.finish()?;
    }
    for (io, frame) in frames.drain(..) {
        io.publish_frame(frame);
    }
    Ok(())
}

enum PhysicsCommand {
    Reset(crate::RobotId),
    #[cfg(feature = "mcp")]
    Synchronize(crossbeam_channel::Sender<()>),
}

pub struct PhysicsWorker {
    playback: Arc<Playback>,
    commands: crossbeam_channel::Sender<PhysicsCommand>,
    stop: Arc<AtomicBool>,
    failure: Option<String>,
    ready: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Result<(), String>>>,
}
impl PhysicsWorker {
    pub(crate) fn start_team(physics: SharedPhysics, team: crate::team::Team) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let initialized = ready.clone();
        let playback = Arc::new(Playback::default());
        let pacing_settings = playback.clone();
        let (commands, requests) = crossbeam_channel::unbounded();
        let run = move || {
            let cameras = rayon::ThreadPoolBuilder::new()
                .num_threads(4)
                .thread_name(|i| format!("simulator-cam-{i}"))
                .build()
                .map_err(|e| format!("Camera workers: {e}"))?;
            let publications = ObservationWorkers::new(4)?;
            let mut pacing = Pacing::new();
            let mut states = RobotStates::new();
            let mut sensors = Sensors::default();
            let mut generation = None;
            let mut match_started = false;
            let mut pending_frames = Vec::new();
            while !stopped.load(Ordering::Acquire) {
                let mut started = Instant::now();
                if let Some(error) = team.poll_controller() {
                    return Err(error);
                }
                let period;
                let mut advanced = false;
                if let Some(mut world) = physics.try_lock() {
                    physics.apply_edits(&mut world);
                    if let Some(error) = physics.take_edit_error() {
                        return Err(error);
                    }
                    // Read bindings after applying scene edits so a joining robot cannot
                    // miss its generation if the UI adds it between two physics steps.
                    let members = team.members();
                    for member in &members {
                        if let Some(error) = member.io.poll() {
                            return Err(format!("Player {}: {error}", member.id));
                        }
                    }
                    let rebuilt = generation != Some(world.generation);
                    if rebuilt {
                        rebind(&mut world, &team, &members, &mut states, &publications)?;
                        generation = Some(world.generation);
                        // Scene compilation and robot startup are outside playback time.
                        pacing.deadline = None;
                        started = Instant::now();
                    }
                    for request in requests.try_iter() {
                        match request {
                            PhysicsCommand::Reset(id) => {
                                if let Some(member) = members.iter().find(|m| m.id == id)
                                    && let Some(state) = states.get_mut(&id)
                                {
                                    state.reset(&mut world, member, &team)?;
                                }
                            }
                            #[cfg(feature = "mcp")]
                            PhysicsCommand::Synchronize(done) => {
                                let _ = done.send(());
                            }
                        }
                    }
                    period = Duration::from_secs_f64(world.data().model_opt().timestep);
                    let running = world.mode == SimulationMode::Running;
                    if !running {
                        finish_publications(&mut states, &mut pending_frames)?;
                    }
                    let ready = states.len() == members.len();
                    initialized.store(ready, Ordering::Release);
                    if running || !ready || rebuilt {
                        if running {
                            world.prepare_step(|data| {
                                if !pending_frames.is_empty() {
                                    finish_publications(&mut states, &mut pending_frames)?;
                                }
                                for member in &members {
                                    if let Some(state) = states.get_mut(&member.id) {
                                        // Every active-motion tick consumes a new motor packet.
                                        // This backpressure keeps policy/servo delay bounded as
                                        // physics throughput increases.
                                        member.io.finish_actuator_cycle(
                                            state.command_sequence,
                                            &stopped,
                                        )?;
                                        if let Some(startup) = &mut state.startup
                                            && startup.advance(&member.io)?
                                        {
                                            state.startup = None;
                                        }
                                        let control = member.io.actuator_control_ref();
                                        state.controller.apply(&state.binding, data, &control);
                                        state.command_sequence = control.command_sequence();
                                    }
                                }
                                Ok(())
                            })?;
                            advanced = true;
                        }
                        if !running {
                            world.forward();
                        }
                        // Publish the opening Ready state even when the scene starts paused.
                        if (running || (ready && !match_started))
                            && let Some(referee) = team.referee()
                        {
                            match_started = true;
                            referee.update(
                                &mut world,
                                &members,
                                &mut states,
                                if running { period } else { Duration::ZERO },
                            )?;
                        }
                        sensors.capture(
                            &world,
                            &members,
                            &states,
                            &team,
                            &cameras,
                            rebuilt || !ready,
                        );
                    }
                    for state in states.values_mut() {
                        state.publisher.finish()?;
                    }
                    for (id, io, observation, time, frame) in sensors.samples.drain(..) {
                        let state = states.get_mut(&id).unwrap();
                        state.publisher.send(observation, time)?;
                        if let Some(frame) = frame {
                            pending_frames.push((io, frame));
                        }
                    }
                    if advanced {
                        world.integrate();
                        team.advance(period)
                            .map_err(|error| format!("Simulation clock: {error:#}"))?;
                        // Stop at the same boundary as the clock update, even at fast playback.
                        if let Some(steps) = &mut world.remaining_steps {
                            *steps -= 1;
                            if *steps == 0 {
                                world.mode = SimulationMode::Paused;
                                world.remaining_steps = None;
                            }
                        }
                    }
                    physics.publish_view_if_requested(&world);
                } else {
                    // A scene reader only borrowed the world. Retry promptly rather
                    // than spending an entire physics tick idle after it releases it.
                    period = Duration::from_micros(100);
                }
                pacing.finish(started, period, advanced, &pacing_settings);
            }
            finish_publications(&mut states, &mut pending_frames)
        };
        let thread = thread::Builder::new()
            .name("simulator-physics".into())
            .spawn(run)
            .expect("failed to start physics worker");
        Self {
            playback,
            commands,
            stop,
            ready,
            failure: None,
            thread: Some(thread),
        }
    }

    pub(crate) fn reset_robot(&self, id: crate::RobotId) {
        // A disconnected worker reports the underlying failure through poll().
        let _ = self.commands.send(PhysicsCommand::Reset(id));
    }

    /// Wait for rebinds and reset commands before acknowledging a paused scene edit.
    #[cfg(feature = "mcp")]
    pub(crate) fn synchronize(&self) -> color_eyre::Result<()> {
        let (done, reply) = crossbeam_channel::bounded(1);
        self.commands
            .send(PhysicsCommand::Synchronize(done))
            .map_err(|_| color_eyre::eyre::eyre!("Physics worker stopped"))?;
        reply.recv_timeout(Duration::from_secs(5))?;
        Ok(())
    }

    pub(crate) fn speed(&self) -> Speed {
        self.playback.speed()
    }
    pub(crate) fn set_speed(&self, speed: Speed) {
        self.playback.speed.store(speed as u8, Ordering::Relaxed);
    }
    pub(crate) fn actual_speed(&self) -> f32 {
        f32::from_bits(self.playback.actual.load(Ordering::Relaxed))
    }

    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn poll(&mut self) -> Option<String> {
        if self.failure.is_none()
            && self
                .thread
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
        {
            self.failure = Some(match self.thread.take().unwrap().join() {
                Ok(Err(error)) => error,
                Ok(Ok(())) => "Physics worker exited unexpectedly".into(),
                Err(_) => "Physics worker panicked".into(),
            });
        }
        self.failure.clone()
    }
}
impl Drop for PhysicsWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[path = "profile_tests.rs"]
mod tests;
