//! Use the same robot bindings, physics worker and clock as the interactive scene.
use std::{path::PathBuf, time::Duration};

use bevy::prelude::*;
use color_eyre::eyre::{Result, ensure};

use crate::{
    Configuration, Roster,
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
        let parameters = team.ball_parameters();
        let radius = field.dimensions.ball_radius.into();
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
pub(crate) fn schedule_steps(physics: &SharedPhysics, duration: Duration) -> Result<()> {
    let mut world = physics.lock();
    let step = Duration::from_secs_f64(world.data().model_opt().timestep);
    let steps = duration.as_nanos().div_ceil(step.as_nanos());
    if steps > 0 {
        world.remaining_steps = Some(steps.try_into()?);
        world.mode = SimulationMode::Running;
    }
    Ok(())
}

/// Always reap the players, preserving the original simulation error on failure.
pub(crate) fn run_for(physics: SharedPhysics, team: &Team, duration: Duration) -> Result<()> {
    let result = PhysicsWorker::run_for(physics, team.clone(), duration);
    #[cfg(all(unix, feature = "external"))]
    {
        let stopped = team.stop_external(result.is_err());
        result.and(stopped)
    }
    #[cfg(not(all(unix, feature = "external")))]
    result
}

/// Run for a fixed amount of simulation time and return the session directory.
pub fn run_headless(
    runtime: &tokio::runtime::Runtime,
    configuration: Configuration,
    duration: Duration,
    roster: Roster,
) -> Result<PathBuf> {
    #[cfg(all(unix, feature = "external"))]
    if !roster.players.is_empty() {
        crate::external::validate_duration(duration)?;
    }
    let result = (|| {
        let team = Team::new(runtime, configuration, roster)?;
        let (_app, physics) = scene(&team, true);
        run_for(physics, &team, duration)?;
        Ok::<_, color_eyre::Report>(team.recording_directory().to_owned())
    })();
    let errors = crate::finish_recordings();
    let directory = result?;
    ensure!(errors.is_empty(), "Recording failed: {}", errors.join(", "));
    Ok(directory)
}
