//! Physics and sensor publication run independently of the window and render loop.
use crate::{
    bevy_mujoco::{MujocoWorld, SharedPhysics, SimulationMode},
    driver::RobotCycle,
    robot_io::{GroundContacts, RobotBinding},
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

pub(crate) struct RobotState {
    binding: RobotBinding,
    controller: crate::simulated_sdk::Controller,
    cycle: RobotCycle,
}

impl RobotState {
    fn reset(
        &mut self,
        world: &mut MujocoWorld,
        member: &Member,
        team: &Team,
    ) -> Result<(), String> {
        let away = member.io.away();
        let slot =
            crate::team::on_field_side(member.pose, (member.pose.translation.x > 0.0) != away);
        self.reset_at(world, member, team.starting_pose(member.id, slot), away)
    }

    pub(crate) fn starting(&self) -> bool {
        self.cycle.starting()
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
        away: bool,
    ) -> Result<(), String> {
        self.place(world, member.entity.unwrap(), pose)?;
        self.controller = Default::default();
        self.cycle.reset(away)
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
                    cycle: member.io.bind(),
                }
            }
        };
        states.insert(member.id, state);
    }
    Ok(())
}

#[derive(Default)]
struct Sensors {
    contacts: GroundContacts,
    last_frame: Option<ros_z::time::Time>,
    sequence: u64,
    observations: Vec<(usize, crate::robot_io::Observation)>,
    robot_positions: Vec<(crate::RobotId, crate::observations::RobotTarget)>,
    pending_frames: bool,
}

impl Sensors {
    fn capture(
        &mut self,
        world: &mut MujocoWorld,
        members: &[Member],
        states: &mut RobotStates,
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
        }
        let camera_due = states
            .values()
            .any(|state| state.cycle.camera_due(frame_due, running));
        #[cfg(all(unix, feature = "external"))]
        let world_due = running && states.values().any(|s| s.cycle.world_due());
        #[cfg(not(all(unix, feature = "external")))]
        let world_due = false;
        if !camera_due && !world_due {
            return;
        }
        let balls = crate::observations::balls(world);
        if camera_due {
            self.robot_positions.clear();
            self.robot_positions
                .extend(self.observations.iter().map(|(index, observation)| {
                    let member = &members[*index];
                    (
                        member.id,
                        crate::observations::RobotTarget::new(
                            observation,
                            member.jerseys.color(member.id),
                        ),
                    )
                }));
        }
        #[cfg(all(unix, feature = "external"))]
        if world_due {
            let frame = Arc::new(crate::observations::WorldSnapshot {
                ball: balls.first().cloned(),
                players: self
                    .observations
                    .iter()
                    .map(|(i, o)| crate::observations::WorldPlayer {
                        id: members[*i].id,
                        ground_position: o.ground_to_world.translation.vector.xy(),
                        trunk_rotation: o.robot_to_world.rotation,
                    })
                    .collect(),
            });
            for state in states.values_mut() {
                state.cycle.set_world(&frame);
            }
        }
        if !camera_due {
            return;
        }
        self.pending_frames |= frame_due;
        // Both sequences are in slot order, excluding members without a binding.
        let due: Vec<_> = states
            .iter_mut()
            .zip(&self.observations)
            .filter_map(|((id, state), (index, sample))| {
                let member = &members[*index];
                debug_assert_eq!(*id, member.id);
                state.cycle.camera_due(frame_due, running).then_some((
                    member,
                    &mut state.cycle,
                    sample,
                ))
            })
            .collect();
        let data = world.data();
        #[cfg(all(unix, feature = "external"))]
        let observations = team.simulator_parameters().observations;
        let capture =
            |(member, cycle, sample): (&Member, &mut RobotCycle, &crate::robot_io::Observation)| {
                let scene = crate::observations::CameraScene {
                    #[cfg(all(unix, feature = "external"))]
                    observations: &observations,
                    viewer: member.id,
                    data,
                    sample,
                    field: &team.configuration().field,
                    balls: &balls,
                    players: &self.robot_positions,
                };
                cycle.capture(
                    scene,
                    time,
                    self.sequence,
                    world.object_epoch(member.entity.unwrap()),
                );
            };
        if due.len() > 1 {
            cameras.install(|| due.into_par_iter().for_each(capture));
        } else {
            due.into_iter().for_each(capture);
        }
    }

    // Camera inputs must follow their corresponding body inputs.
    fn finish_publications(&mut self, states: &mut RobotStates) -> Result<(), String> {
        for state in states.values_mut() {
            state.cycle.finish_publication()?;
        }
        if std::mem::take(&mut self.pending_frames) {
            for state in states.values_mut() {
                state.cycle.publish_frame();
            }
        }
        Ok(())
    }
}

// All players reply concurrently. Allow the slowest deadline in addition to
// the simulator's normal budget for startup, resets and native robot work.
fn headless_stall_timeout(deadlines: impl Iterator<Item = Duration>) -> Duration {
    Duration::from_secs(30).saturating_add(deadlines.max().unwrap_or_default())
}

pub struct PhysicsWorker {
    playback: Arc<Playback>,
    reset: crossbeam_channel::Sender<crate::RobotId>,
    stop: Arc<AtomicBool>,
    #[cfg(all(unix, feature = "external"))]
    cancel_steps: tokio_util::sync::CancellationToken,
    failure: Option<String>,
    ready: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Result<(), String>>>,
}
impl PhysicsWorker {
    pub(crate) fn start_team(physics: SharedPhysics, team: crate::team::Team) -> Self {
        Self::start(
            physics,
            team,
            false,
            #[cfg(test)]
            None,
        )
    }

    pub(crate) fn run_for(
        physics: SharedPhysics,
        team: Team,
        duration: Duration,
    ) -> color_eyre::Result<()> {
        if duration.is_zero() {
            return Ok(());
        }
        crate::headless::schedule_steps(&physics, duration)?;
        let stall_timeout = headless_stall_timeout(
            team.members()
                .iter()
                .map(|member| member.io.reply_timeout()),
        );
        let mut worker = Self::start(
            physics,
            team.clone(),
            true,
            #[cfg(test)]
            None,
        );
        let mut previous = team.now();
        let mut last_tick = Instant::now();
        while !worker.thread.as_ref().unwrap().is_finished() {
            thread::sleep(Duration::from_millis(10));
            let now = team.now();
            if now != previous {
                previous = now;
                last_tick = Instant::now();
            }
            color_eyre::eyre::ensure!(
                last_tick.elapsed() < stall_timeout,
                "Simulation clock stalled"
            );
        }
        worker
            .thread
            .take()
            .unwrap()
            .join()
            .map_err(|_| color_eyre::eyre::eyre!("Physics worker panicked"))?
            .map_err(|e| color_eyre::eyre::eyre!(e))
    }

    fn start(
        physics: SharedPhysics,
        team: Team,
        stop_at_limit: bool,
        #[cfg(test)] mut benchmark: Option<benchmark::Measurements>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        #[cfg(all(unix, feature = "external"))]
        let cancel_steps = tokio_util::sync::CancellationToken::new();
        #[cfg(all(unix, feature = "external"))]
        let cancelled = cancel_steps.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let initialized = ready.clone();
        let playback = Arc::new(Playback::default());
        let pacing_settings = playback.clone();
        let (reset, requests) = crossbeam_channel::unbounded();
        let run = move || {
            let cameras = rayon::ThreadPoolBuilder::new()
                .num_threads(4)
                .thread_name(|i| format!("simulator-cam-{i}"))
                .build()
                .map_err(|e| format!("Camera workers: {e}"))?;
            let mut pacing = Pacing::new();
            let mut states = RobotStates::new();
            let mut sensors = Sensors::default();
            let mut generation = None;
            let mut match_started = false;
            #[cfg(all(unix, feature = "external"))]
            let mut steps = crate::driver::StepBatch::default();
            while !stopped.load(Ordering::Acquire) {
                let mut started = Instant::now();
                if let Some(error) = team.poll_controller() {
                    return Err(error);
                }
                let period;
                let mut advanced = false;
                let mut finished = false;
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
                        rebind(&mut world, &team, &members, &mut states)?;
                        generation = Some(world.generation);
                        // Scene compilation and robot startup are outside playback time.
                        pacing.deadline = None;
                        started = Instant::now();
                    }
                    for id in requests.try_iter() {
                        if let Some(member) = members.iter().find(|m| m.id == id)
                            && let Some(state) = states.get_mut(&id)
                        {
                            state.reset(&mut world, member, &team)?;
                        }
                    }
                    period = Duration::from_secs_f64(world.data().model_opt().timestep);
                    let running = world.mode == SimulationMode::Running;
                    if !running {
                        sensors.finish_publications(&mut states)?;
                    }
                    let ready = states.len() == members.len();
                    initialized.store(ready, Ordering::Release);
                    if running || !ready || rebuilt {
                        if running {
                            world.prepare_step(|data| {
                                if sensors.pending_frames {
                                    sensors.finish_publications(&mut states)?;
                                }
                                for member in &members {
                                    if let Some(state) = states.get_mut(&member.id) {
                                        // Every active-motion tick consumes a new motor packet.
                                        // This backpressure keeps policy/servo delay bounded as
                                        // physics throughput increases.
                                        #[cfg(test)]
                                        let wait = benchmark.as_ref().map(|_| Instant::now());
                                        let control = state.cycle.finish_step(&stopped)?;
                                        #[cfg(test)]
                                        if let (Some(stats), Some(wait)) = (&mut benchmark, wait) {
                                            stats.wait(wait.elapsed());
                                        }
                                        state.controller.apply(&state.binding, data, &control);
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
                            &mut world,
                            &members,
                            &mut states,
                            &team,
                            &cameras,
                            rebuilt || !ready,
                        );
                    }
                    for state in states.values_mut() {
                        state.cycle.finish_publication()?;
                    }
                    let time = team.now();
                    for (index, observation) in sensors.observations.drain(..) {
                        let id = members[index].id;
                        let state = states.get_mut(&id).unwrap();
                        state
                            .cycle
                            .begin_step(observation, time, advanced)
                            .map_err(|error| format!("Player {id}: {error}"))?;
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
                                finished = stop_at_limit;
                            }
                        }
                    }
                    physics.publish_view_if_requested(&world);
                } else {
                    // A scene reader only borrowed the world. Retry promptly rather
                    // than spending an entire physics tick idle after it releases it.
                    period = Duration::from_micros(100);
                }
                // No driver may wait on an external process while holding the world lock.
                #[cfg(all(unix, feature = "external"))]
                {
                    #[cfg(test)]
                    let wait = benchmark.as_ref().map(|_| Instant::now());
                    steps.finish(states.values_mut().map(|s| &mut s.cycle), &cancelled)?;
                    #[cfg(test)]
                    if let (Some(stats), Some(wait)) = (&mut benchmark, wait) {
                        stats.wait(wait.elapsed());
                    }
                }
                if finished {
                    break;
                }
                #[cfg(test)]
                if advanced && let Some(stats) = &mut benchmark {
                    if stats.tick(started, period) {
                        break;
                    }
                    continue;
                }
                pacing.finish(started, period, advanced, &pacing_settings);
            }
            sensors.finish_publications(&mut states)
        };
        let thread = thread::Builder::new()
            .name("simulator-physics".into())
            .spawn(run)
            .expect("failed to start physics worker");
        Self {
            playback,
            reset,
            stop,
            #[cfg(all(unix, feature = "external"))]
            cancel_steps,
            ready,
            failure: None,
            thread: Some(thread),
        }
    }

    pub(crate) fn reset_robot(&self, id: crate::RobotId) {
        // A disconnected worker reports the underlying failure through poll().
        let _ = self.reset.send(id);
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

    pub(crate) fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(all(unix, feature = "external"))]
        self.cancel_steps.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for PhysicsWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
#[path = "profile_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "benchmark.rs"]
mod benchmark;
