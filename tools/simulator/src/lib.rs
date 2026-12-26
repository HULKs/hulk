//! Local K1 simulation with native Bevy and headless front ends.
use bevy::prelude::*;
use bevy_egui::{
    EguiContext, EguiInput, EguiPostUpdateSet, EguiPreUpdateSet, EguiPrimaryContextPass,
    PrimaryEguiContext, egui,
};
use color_eyre::Result;
use hud::Match;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use team::Team;
use tokio::runtime::Handle;

mod controller;
mod demand;
mod driver;
#[cfg(all(unix, feature = "external"))]
mod external;
#[cfg(all(unix, feature = "external"))]
pub use external::{CameraFeatures, ExternalPlayer, run_external};
mod field;
mod headless;
mod hud;
pub use headless::run_headless;
mod network;
mod team;
#[cfg(all(unix, feature = "external"))]
pub mod team_selection;
pub use field::{BallSize, FieldConfiguration};
#[cfg(not(all(unix, feature = "external")))]
use team::Roster as RosterPlan;
pub use team::{RobotId, Roster, TeamId, TeamNames, robot_id, robot_namespace};
#[cfg(all(unix, feature = "external"))]
use team_selection::RosterPlan;
mod autoref;
mod behavior_inputs;
mod bevy_mujoco;
mod buttons;
mod camera;
mod observations;
mod parameters;
mod paths;
pub use autoref::{Competition, Division, RefereeMode};
pub use paths::Paths;
mod profiles;
mod readiness;
mod reference;
mod robot_io;
mod robotics;
mod scene;
mod sensors;
pub mod setup;
mod simulated_sdk;
mod simulation;
mod telemetry;
mod theme;
pub mod transport;
mod viewport;
mod whistle;

use bevy_mujoco::{SharedPhysics, SimulationMode};
pub use profiles::{Estimators, Profile};
pub use robotics::Configuration;
pub use scene::Graphics;
pub use telemetry::finish_recordings;

struct PreparedSimulator {
    assets: scene::visual::PreparedAssets,
    team: team::Team,
}
impl PreparedSimulator {
    async fn new(
        runtime: Handle,
        configuration: Configuration,
        cancelled: Arc<AtomicBool>,
        roster: Roster,
    ) -> Result<Self> {
        {
            use mujoco_rs::prelude::MjSpec;
            let mut spec = MjSpec::from_xml(configuration.paths.robot())?;
            spec.compile()?;
        }
        let assets = scene::visual::PreparedAssets::load(&configuration.paths)?;
        let team = Team::new_cancellable(runtime, configuration, cancelled, roster).await?;
        team.enable_controller().await?;
        Ok(Self { team, assets })
    }
}

#[derive(bevy::ecs::schedule::ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
struct MatchStart;

#[derive(Resource)]
struct Application {
    runtime: Handle,
    endpoint: String,
    setup: setup::Setup,
    saving: Option<tokio::task::JoinHandle<Vec<String>>>,
    starting: Option<tokio::task::JoinHandle<Result<PreparedSimulator>>>,
    cancelled: Arc<AtomicBool>,
    #[cfg(all(unix, feature = "external"))]
    preparing: tokio::sync::watch::Sender<Option<team_selection::BuildProgress>>,
    cancel_requested: bool,
    error: Option<String>,
}
impl Application {
    fn start(&mut self, plan: Option<RosterPlan>) -> Result<()> {
        let config = self
            .setup
            .settings
            .configuration(&self.setup.defaults, Some(self.endpoint.clone()))?;
        let runtime = self.runtime.clone();
        #[cfg(all(unix, feature = "external"))]
        let (plan, build_log, preparing) = (
            match plan {
                Some(plan) => plan,
                None => self.setup.settings.roster_plan()?,
            },
            self.setup.settings.build_log,
            self.preparing.clone(),
        );
        self.cancel_requested = false;
        self.cancelled = Arc::new(AtomicBool::new(false));
        let cancelled = self.cancelled.clone();
        self.starting = Some(self.runtime.spawn_blocking(move || {
            #[cfg(all(unix, feature = "external"))]
            let roster = {
                let result = plan.prepare(
                    &config.paths.root,
                    build_log,
                    Some(&cancelled),
                    |progress| {
                        preparing.send_replace(Some(progress.clone()));
                    },
                );
                preparing.send_replace(None);
                result?
            };
            #[cfg(not(all(unix, feature = "external")))]
            let roster = plan.unwrap_or_default();
            roster.print_twix(&config, false)?;
            runtime.block_on(PreparedSimulator::new(
                runtime.clone(),
                config,
                cancelled,
                roster,
            ))
        }));
        self.error = None;
        Ok(())
    }
}
impl Drop for Application {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(task) = self.starting.take() {
            let _ = self.runtime.block_on(task);
        }
        if let Some(task) = self.saving.take() {
            match self.runtime.block_on(task) {
                Ok(errors) if errors.is_empty() => {}
                Ok(errors) => tracing::error!("{}", errors.join("\n")),
                Err(error) => tracing::error!("Recording finalization failed: {error}"),
            }
        }
    }
}

fn prepare(world: &mut World) {
    let mut app = world.resource_mut::<Application>();
    if app.saving.as_ref().is_some_and(|task| task.is_finished()) {
        let task = app.saving.take().unwrap();
        app.error = match app.runtime.block_on(task) {
            Ok(errors) if errors.is_empty() => None,
            Ok(errors) => Some(errors.join("\n")),
            Err(error) => Some(format!("Recording finalization failed: {error}")),
        };
    }
    if !app.starting.as_ref().is_some_and(|task| task.is_finished()) {
        return;
    }
    let task = app.starting.take().unwrap();
    let result = app
        .runtime
        .block_on(task)
        .map_err(color_eyre::Report::from)
        .and_then(|v| v);
    if app.cancel_requested {
        return;
    }
    let prepared = match result {
        Ok(value) => value,
        Err(error) => {
            eprintln!("Could not start match: {error:#}");
            app.error = Some(format!("{error:#}"));
            return;
        }
    };
    let graphics = app.setup.settings.graphics;
    let team = prepared.team;
    world.insert_resource(team.clone());
    world.insert_resource(graphics);
    prepared.assets.install(world);
    world.run_schedule(MatchStart);
    let physics = world.resource::<SharedPhysics>().clone();
    physics.lock().mode = SimulationMode::Paused;
    world.insert_resource(Match::new(team, physics));
}

fn end_match(world: &mut World) {
    world.remove_resource::<Match>();
    world.remove_resource::<Team>();
    scene::visual::clear(world);
    // All top-level 3D objects belong to this match. The window and UI camera survive.
    let roots = world
        .query_filtered::<Entity, (With<Transform>, Without<ChildOf>, Without<Camera2d>)>()
        .iter(world)
        .collect::<Vec<_>>();
    for entity in roots {
        world.despawn(entity);
    }
    world.insert_resource(SharedPhysics::default());
    let mut app = world.resource_mut::<Application>();
    app.saving = Some(app.runtime.spawn_blocking(finish_recordings));
}

// bevy_egui does not forward these window changes. Release held buttons and
// pointer capture even when the release event happens in a different window.
fn window_input(
    window: Single<&Window>,
    mut left: MessageReader<bevy::window::CursorLeft>,
    mut input: Single<&mut EguiInput, With<PrimaryEguiContext>>,
) {
    input.focused = window.focused;
    if left.read().count() > 0 {
        input.events.push(egui::Event::PointerGone);
    }
}

fn interface(world: &mut World) -> bevy::prelude::Result {
    let context = world
        .query_filtered::<&mut EguiContext, With<PrimaryEguiContext>>()
        .single_mut(world)?
        .get_mut()
        .clone();
    let mut ui = egui::Ui::new(
        context.clone(),
        "simulator".into(),
        egui::UiBuilder::new()
            .layer_id(egui::LayerId::background())
            .max_rect(context.viewport_rect()),
    );
    if world.contains_resource::<Match>() {
        let previous = *world.resource::<Graphics>();
        let end = world.resource_scope(|world, mut live: Mut<Match>| live.ui(&mut ui, world));
        let graphics = *world.resource::<Graphics>();
        if previous != graphics {
            let mut app = world.resource_mut::<Application>();
            app.setup.settings.graphics = graphics;
            setup::Settings::save_graphics(graphics);
        }
        if end {
            end_match(world);
        }
    } else {
        let app = world.resource_mut::<Application>().into_inner();
        let busy = if app.starting.is_some() {
            Some(setup::Busy::Starting)
        } else if app.saving.is_some() {
            Some(setup::Busy::Saving)
        } else {
            None
        };
        if app.setup.ui(&mut ui, busy, &mut app.error) {
            match app.start(None) {
                Ok(()) => app.setup.settings.save(),
                Err(error) => app.error = Some(format!("{error:#}")),
            }
        }
        #[cfg(all(unix, feature = "external"))]
        if let Some(progress) = app.preparing.borrow().as_ref()
            && setup::preparing_team(&ui, progress, app.cancel_requested)
        {
            app.cancel_requested = true;
            app.cancelled.store(true, Ordering::Release);
        }
    }
    Ok(())
}

pub fn run(
    runtime: Handle,
    endpoint: String,
    settings: setup::Settings,
    paths: Paths,
    start: Option<RosterPlan>,
) -> Result<()> {
    let mut state = Application {
        runtime,
        endpoint,
        setup: setup::Setup::new(settings, paths),
        saving: None,
        starting: None,
        cancelled: default(),
        #[cfg(all(unix, feature = "external"))]
        preparing: tokio::sync::watch::channel(None).0,
        cancel_requested: false,
        error: None,
    };
    if start.is_some() {
        state.start(start)?;
    }
    let exit = App::new()
        .insert_resource(state)
        .add_plugins(
            DefaultPlugins
                .set(bevy::log::LogPlugin {
                    filter: "warn,ros_z=error,zenoh=error,wgpu=error".into(),
                    ..default()
                })
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "HULKs Simulator".into(),
                        resolution: (1440, 900).into(),
                        ..default()
                    }),
                    ..default()
                }),
        )
        .add_plugins((
            scene::display::DisplayPlugin,
            bevy_mujoco::MujocoWorldPlugin,
            scene::field::FieldPlugin,
            scene::ObjectsPlugin,
            simulation::MotionSimulationPlugin,
        ))
        .configure_sets(
            PostUpdate,
            EguiPostUpdateSet::EndPass.before(TransformSystems::Propagate),
        )
        .add_systems(First, prepare)
        .add_systems(
            PreUpdate,
            window_input
                .after(EguiPreUpdateSet::ProcessInput)
                .before(EguiPreUpdateSet::BeginPass),
        )
        .add_systems(EguiPrimaryContextPass, interface)
        .add_systems(Last, viewport::release_cursor)
        .run();
    let errors = finish_recordings();
    color_eyre::eyre::ensure!(errors.is_empty(), "{}", errors.join("\n"));
    color_eyre::eyre::ensure!(exit.is_success(), "Simulator exited with {exit:?}");
    Ok(())
}
