//! Use the same robot bindings, physics worker and clock as the interactive scene.
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use bevy::prelude::*;
use color_eyre::{
    Result,
    eyre::{ensure, eyre},
};

use crate::{
    Configuration,
    bevy_mujoco::{MujocoWorldPlugin, SharedPhysics, SimulationMode},
    scene::{ball, field, goal, robot, stadium},
    simulation::PhysicsWorker,
    team::Team,
};

pub(crate) fn bind_scene(app: &mut App, team: &Team) {
    for member in team.members() {
        if member.entity.is_none() {
            let entity = app
                .world_mut()
                .spawn((robot::mjcf_object(&team.configuration().paths), member.pose))
                .id();
            team.bind(member.id, entity);
        }
    }
    app.update();
}

pub(crate) fn scene(team: &Team, with_ball: bool) -> (App, SharedPhysics) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
    let field = &team.configuration().field;
    let mut dimensions = goal::GoalDimensions::from(&field.dimensions);
    dimensions.height = field.goal_height.into();
    for pose in field::goal_transforms(&field.dimensions) {
        app.world_mut().spawn((goal::mjcf_object(dimensions), pose));
    }
    app.world_mut().spawn(stadium::barrier(&field.dimensions));
    if with_ball {
        add_ball(&mut app, team, Transform::default());
    }
    bind_scene(&mut app, team);
    let physics = app.world().resource::<SharedPhysics>().clone();
    (app, physics)
}

pub(crate) fn add_ball(app: &mut App, team: &Team, pose: Transform) -> Entity {
    let member = team.selected().expect("a new team has a starting player");
    let parameters = member.io.parameters.snapshot().typed().ball.clone();
    let radius = member.io.field_dimensions.ball_radius.into();
    app.world_mut()
        .spawn((ball::mjcf_object(radius, parameters), pose, ball::Ball))
        .id()
}

/// The owner thread drives Bevy. The worker exclusively advances the physics clock.
pub(crate) struct Session {
    pub worker: PhysicsWorker,
    pub app: App,
    pub team: Team,
    pub timestep: Duration,
    pub origin: ros_z::time::Time,
}

impl Session {
    pub fn new(team: Team) -> Result<Self> {
        let (app, physics) = scene(&team, true);
        let origin = team.now();
        let timestep = Duration::from_secs_f64(physics.lock().data().model_opt().timestep);
        let worker = PhysicsWorker::start_team(physics, team.clone());
        let mut session = Self {
            worker,
            app,
            team,
            timestep,
            origin,
        };
        session.wait_ready()?;
        Ok(session)
    }

    pub fn physics(&self) -> &SharedPhysics {
        self.app.world().resource()
    }

    pub fn check(&mut self) -> Result<()> {
        if let Some(error) = self.worker.poll() {
            return Err(eyre!(error));
        }
        Ok(())
    }

    fn wait_ready(&mut self) -> Result<()> {
        let start = Instant::now();
        while !self.worker.ready() {
            self.check()?;
            ensure!(
                start.elapsed() < Duration::from_secs(30),
                "Physics startup stalled"
            );
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    pub fn steps(&self) -> u64 {
        (self.team.now().duration_since(self.origin).as_nanos() / self.timestep.as_nanos()) as u64
    }

    /// Returns the number of completed steps. An interrupted advance always leaves physics paused.
    pub fn advance(&mut self, steps: u64, cancelled: impl Fn() -> bool) -> Result<u64> {
        ensure!(steps > 0, "Steps must be positive");
        let start = {
            let mut world = self.physics().lock();
            ensure!(
                world.mode == SimulationMode::Paused,
                "Pause before advancing"
            );
            if cancelled() {
                return Ok(0);
            }
            world.remaining_steps = Some(steps);
            world.mode = SimulationMode::Running;
            self.steps()
        };
        let mut previous = start;
        let mut last_tick = Instant::now();
        loop {
            self.check()?;
            let now = self.steps();
            if now != previous {
                previous = now;
                last_tick = Instant::now();
            }
            let stalled = last_tick.elapsed() >= Duration::from_secs(30);
            if now - start >= steps || cancelled() || stalled {
                let mut world = self.physics().lock();
                world.mode = SimulationMode::Paused;
                world.remaining_steps = None;
                ensure!(!stalled, "Simulation clock stalled");
                return Ok(self.steps() - start);
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Round up so the last physics tick reaches the requested duration.
pub(crate) fn steps_for_duration(duration: Duration, timestep: Duration) -> Result<u64> {
    Ok(duration
        .as_nanos()
        .div_ceil(timestep.as_nanos())
        .try_into()?)
}

/// Run for a fixed amount of simulation time and return the session directory.
pub fn run_headless(
    runtime: &tokio::runtime::Runtime,
    configuration: Configuration,
    duration: Duration,
) -> Result<PathBuf> {
    let result = (|| {
        let team = runtime.block_on(Team::new(runtime.handle().clone(), configuration))?;
        let mut session = Session::new(team)?;
        let steps = steps_for_duration(duration, session.timestep)?;
        if steps > 0 {
            session.advance(steps, || false)?;
        }
        Ok::<_, color_eyre::Report>(session.team.recording_directory().to_owned())
    })();
    let errors = crate::finish_recordings();
    let directory = result?;
    ensure!(errors.is_empty(), "Recording failed: {}", errors.join(", "));
    Ok(directory)
}
