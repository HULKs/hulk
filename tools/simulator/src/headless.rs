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
        let member = team.selected().expect("a new team has a starting player");
        let parameters = member.io.parameters.snapshot().typed().ball.clone();
        let radius = member.io.field_dimensions.ball_radius.into();
        app.world_mut().spawn((
            ball::mjcf_object(radius, parameters),
            Transform::default(),
            ball::Ball,
        ));
    }
    bind_scene(&mut app, team);
    let physics = app.world().resource::<SharedPhysics>().clone();
    (app, physics)
}

/// Stop on the first physics tick at or beyond the requested duration.
pub(crate) fn run_for(physics: &SharedPhysics, duration: Duration) -> Result<()> {
    let mut world = physics.lock();
    let step = Duration::from_secs_f64(world.data().model_opt().timestep);
    let steps = duration.as_nanos().div_ceil(step.as_nanos());
    if steps > 0 {
        world.remaining_steps = Some(steps.try_into()?);
        world.mode = SimulationMode::Running;
    }
    Ok(())
}

/// Run for a fixed amount of simulation time and return the session directory.
pub fn run_headless(
    runtime: &tokio::runtime::Runtime,
    configuration: Configuration,
    duration: Duration,
) -> Result<PathBuf> {
    let result = (|| {
        let team = runtime.block_on(Team::new(runtime.handle().clone(), configuration))?;
        let (_app, physics) = scene(&team, true);
        let end = team.now() + duration;
        run_for(&physics, duration)?;
        let mut worker = PhysicsWorker::start_team(physics, team.clone());
        let mut previous = team.now();
        let mut last_tick = Instant::now();
        while previous < end {
            if let Some(error) = worker.poll() {
                return Err(eyre!(error));
            }
            let now = team.now();
            if now > previous {
                previous = now;
                last_tick = Instant::now();
            }
            ensure!(
                last_tick.elapsed() < Duration::from_secs(30),
                "Simulation clock stalled"
            );
            if now < end {
                thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(team.recording_directory().to_owned())
    })();
    let errors = crate::finish_recordings();
    let directory = result?;
    ensure!(errors.is_empty(), "Recording failed: {}", errors.join(", "));
    Ok(directory)
}
