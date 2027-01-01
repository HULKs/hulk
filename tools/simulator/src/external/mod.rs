//! External K1 players in motion trials and matches.
mod camera;
mod matches;
pub use matches::ExternalPlayer;
use std::sync::atomic::Ordering::Relaxed;
pub use wire::CameraFeatures;
mod pending;
use pending::PendingStep;
pub(crate) use pending::StepBatch;
mod protocol;
#[cfg(test)]
mod tests;
mod transport;
mod wire {
    include!(concat!(env!("OUT_DIR"), "/simulator.k1.v1.rs"));
}

use crate::{
    Configuration, RobotId, headless, robot_io::Observation, simulated_sdk::Control, team::Team,
};
use booster::ButtonEventType;
use color_eyre::eyre::{Result, WrapErr, ensure};
use ros_z::time::Time;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};
use tokio::{runtime::Handle, sync::watch};
use transport::Session;

#[cfg(test)]
type Observer = dyn Fn(Time, &Observation, &Control) -> Result<(), String> + Send + Sync;

impl ExternalPlayer {
    pub fn new(executable: impl Into<PathBuf>, directory: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            directory: directory.into(),
            packaged: false,
            world: false,
            default_camera_features: CameraFeatures::All,
            reply_timeout: None,
        }
    }

    async fn connect(&self, setup: &wire::Setup, game: Option<&matches::Match>) -> Result<Session> {
        let (session, subscription) = Session::launch(self, setup).await?;
        if let Some(game) = game {
            *game.subscription.lock().unwrap() = subscription;
        }
        Ok(session)
    }
}

pub(crate) struct ExternalDriver {
    id: RobotId,
    player: ExternalPlayer,
    game: Option<matches::Match>,
    #[cfg(test)]
    observer: std::sync::OnceLock<Box<Observer>>,
    runtime: Handle,
    setup: wire::Setup,
    session: tokio::sync::Mutex<Session>,
    interrupted: AtomicBool,
    pub(crate) reply_timeout: Duration,
    buttons: Mutex<Vec<wire::ButtonEvent>>,
    control: watch::Sender<Control>,
}

impl ExternalDriver {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn pid(&self) -> u32 {
        self.session.try_lock().unwrap().child.id().unwrap()
    }

    async fn start(
        configuration: &Configuration,
        executable: &Path,
        directory: &Path,
        reply_timeout: Option<Duration>,
    ) -> Result<Arc<Self>> {
        Self::launch(
            configuration,
            RobotId::FIRST,
            ExternalPlayer {
                reply_timeout,
                ..ExternalPlayer::new(executable, directory)
            },
            None,
        )
        .await
    }
    async fn launch(
        configuration: &Configuration,
        id: RobotId,
        mut player: ExternalPlayer,
        game: Option<matches::Match>,
    ) -> Result<Arc<Self>> {
        let reply_timeout = player.reply_timeout.unwrap_or(Duration::from_secs(1));
        ensure!(!reply_timeout.is_zero(), "reply timeout must be positive");
        player.executable = player.executable.canonicalize()?;
        player.directory = player.directory.canonicalize()?;
        let mut setup = protocol::setup(id, &configuration.field);
        setup.players_per_team = configuration
            .competition
            .players()
            .min(configuration.robot_count.max(configuration.opponent_count))
            .into();
        setup.world_available = player.world;
        setup.match_available = game.is_some();
        setup.camera_available = game.is_some();
        let session = player.connect(&setup, game.as_ref()).await?;
        Ok(Arc::new(Self {
            id,
            player,
            game,
            #[cfg(test)]
            observer: Default::default(),
            runtime: Handle::current(),
            setup,
            session: tokio::sync::Mutex::new(session),
            interrupted: AtomicBool::new(false),
            reply_timeout,
            buttons: Default::default(),
            control: watch::channel(Control::default()).0,
        }))
    }

    async fn restart(&self) -> Result<()> {
        let mut session = self.session.lock().await;
        session.stop_for_reset().await?;
        *session = self.player.connect(&self.setup, self.game.as_ref()).await?;
        Ok(())
    }

    pub(crate) fn bind(self: Arc<Self>) -> Box<ExternalCycle> {
        Box::new(ExternalCycle {
            driver: self,
            pending: None,
            restart: false,
            previous: None,
            world: None,
            camera: None,
            camera_scratch: Default::default(),
            #[cfg(test)]
            test_frames: Default::default(),
            tick: 0,
        })
    }
    pub(crate) fn button_event(&self, button: i32, event: ButtonEventType) -> Result<()> {
        let pressed = match event {
            ButtonEventType::PressDown => true,
            ButtonEventType::PressUp => false,
            _ => return Ok(()),
        };
        wire::button_event::Button::try_from(button)?;
        let mut queue = self.buttons.lock().unwrap();
        ensure!(queue.len() < 64, "button queue full");
        queue.push(wire::ButtonEvent { button, pressed });
        Ok(())
    }
    pub(crate) fn whistle(&self) {
        if let Some(game) = &self.game {
            let mut queue = game.whistles.lock().unwrap();
            if queue.len() == 64 {
                queue.remove(0);
            }
            queue.push(game.clock.now().as_nanos() as u64);
        }
    }
    pub(crate) fn away(&self) -> bool {
        self.game.as_ref().is_some_and(|g| g.away.load(Relaxed))
    }
    pub(crate) fn penalized(&self) -> bool {
        self.game
            .as_ref()
            .is_some_and(|g| g.penalized.load(Relaxed))
    }
    pub(crate) fn received_second_half_initial(&self) -> bool {
        self.game
            .as_ref()
            .is_some_and(|g| g.initialized.load(Relaxed))
    }
    pub(crate) fn led_color(&self) -> Option<booster::LedColor> {
        self.control.borrow().led
    }
}

struct StepReply {
    control: Control,
    packets: Option<wire::MatchOutput>,
}

pub(crate) struct ExternalCycle {
    driver: Arc<ExternalDriver>,
    pending: Option<PendingStep>,
    restart: bool,
    previous: Option<Time>,
    world: Option<Arc<crate::observations::WorldSnapshot>>,
    camera: Option<wire::CameraFrame>,
    camera_scratch: camera::Scratch,
    #[cfg(test)]
    test_frames: tests::FrameHistory,
    tick: u64,
}

impl ExternalCycle {
    pub(crate) fn camera_due(&self) -> bool {
        self.driver.game.as_ref().is_some_and(|game| {
            let period = game.subscription().camera_every_n_steps;
            self.restart || (period != 0 && self.tick.is_multiple_of(period.into()))
        })
    }
    pub(crate) fn capture_camera(&mut self, scene: crate::observations::CameraScene<'_>) {
        #[cfg(test)]
        {
            self.test_frames.camera_ball = scene.balls.first().map(|b| b.position);
        }
        // The replacement client negotiates after this tick's scene is released.
        let Some(game) = &self.driver.game else {
            return;
        };
        let features = if self.restart {
            CameraFeatures::All
        } else {
            game.subscription().camera_features()
        };
        self.camera = Some(camera::capture(scene, features, &mut self.camera_scratch));
    }
    pub(crate) fn world_due(&self) -> bool {
        self.driver.game.as_ref().is_some_and(|game| {
            let period = game.subscription().world_every_n_steps;
            (self.restart && self.driver.setup.world_available)
                || (period != 0 && self.tick.is_multiple_of(period.into()))
        })
    }
    pub(crate) fn set_world(&mut self, world: Arc<crate::observations::WorldSnapshot>) {
        self.world = Some(world);
    }
    pub(crate) fn begin_step(
        &mut self,
        observation: Observation,
        time: Time,
        advancing: bool,
    ) -> Result<(), String> {
        if !advancing {
            return Ok(());
        }
        if self.pending.is_some() {
            return Err("previous external step is still pending".into());
        }
        if self
            .previous
            .is_some_and(|t| time != t + Duration::from_nanos(protocol::STEP_NS))
        {
            return Err("unexpected external clock increment".into());
        }
        #[cfg(test)]
        if let Some(observer) = self.driver.observer.get() {
            observer(time, &observation, &self.driver.control.borrow())?;
        }
        self.previous = Some(time);
        let driver = self.driver.clone();
        let buttons = std::mem::take(&mut *driver.buttons.lock().unwrap());
        let mode = driver.control.borrow().mode;
        let restart = std::mem::take(&mut self.restart);
        #[cfg(test)]
        let sample =
            self.test_frames
                .capture(&observation, self.camera.is_some(), self.world.as_deref());
        let low = observation.low_state;
        let world = self.world.take();
        let camera = self.camera.take();
        self.tick += 1;
        let input = driver.game.as_ref().map(matches::Match::input);
        self.pending = Some(PendingStep::spawn(&self.driver, async move {
            if restart {
                driver.restart().await?;
            }
            let mut sensors = protocol::sensors(low, time.as_nanos().try_into()?, mode, buttons);
            sensors.r#match = input;
            if let Some(game) = &driver.game {
                let subscription = game.subscription();
                if let Some(mut frame) = camera
                    && subscription.camera_every_n_steps != 0
                {
                    if restart {
                        match subscription.camera_features() {
                            CameraFeatures::All => (),
                            CameraFeatures::ObjectsOnly => frame.markings.clear(),
                            CameraFeatures::MarkingsOnly => frame.objects.clear(),
                        }
                    }
                    frame.time_ns = sensors.time_ns;
                    sensors.camera = Some(Box::new(frame));
                }
                if let Some(world) = world
                    && subscription.world_every_n_steps != 0
                {
                    sensors.world = Some(matches::world(&world, driver.id, driver.away()));
                }
            }
            let mut output = driver
                .session
                .lock()
                .await
                .step(sensors, driver.reply_timeout)
                .await?;
            #[cfg(test)]
            sample.record(&driver, output.r#match.as_ref())?;
            let packets = output.r#match.take();
            let control = protocol::control(output)?;
            Ok(Some(StepReply { control, packets }))
        }));
        Ok(())
    }
    fn pending_step(&mut self) -> Option<PendingStep> {
        if std::mem::take(&mut self.restart) {
            // A paused reset restarts the process without sending a sensor sample.
            let driver = self.driver.clone();
            return Some(PendingStep::spawn(&self.driver, async move {
                driver.restart().await?;
                Ok(None)
            }));
        }
        self.pending.take()
    }
    pub(crate) fn finish_step(
        &mut self,
        _: &AtomicBool,
    ) -> Result<watch::Ref<'_, Control>, String> {
        Ok(self.driver.control.borrow())
    }
    pub(crate) fn reset(&mut self, away: bool) -> Result<(), String> {
        if let Some(game) = &self.driver.game {
            game.reset(away);
        }
        #[cfg(test)]
        {
            self.test_frames = Default::default();
        }
        self.tick = 0;
        self.world = None;
        self.camera = None;
        self.driver.buttons.lock().unwrap().clear();
        self.driver.control.send_replace(Control::default());
        self.previous = None;
        self.restart = true;
        Ok(())
    }
}

pub(crate) fn validate_duration(duration: Duration) -> Result<()> {
    ensure!(
        !duration.is_zero() && duration.as_nanos().is_multiple_of(protocol::STEP_NS.into()),
        "duration must be a positive whole number of 2 ms ticks"
    );
    Ok(())
}

/// Run exactly one external motion client, initially in Damping.
pub fn run_external(
    configuration: Configuration,
    duration: Duration,
    executable: &Path,
    directory: &Path,
    reply_timeout: Option<Duration>,
) -> Result<()> {
    ensure!(
        configuration.robot_count == 1
            && configuration.opponent_count == 0
            && configuration.router.is_none()
            && configuration.mcap_enabled != Some(true),
        "external motion test requires one player, no opponents, no router and recording off"
    );
    configuration
        .field
        .validate()
        .map_err(|error| color_eyre::eyre::eyre!(error))?;
    validate_duration(duration)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let driver = runtime
        .block_on(ExternalDriver::start(
            &configuration,
            executable,
            directory,
            reply_timeout,
        ))
        .wrap_err("Starting external player hulks/1")?;
    run_motion(&runtime, configuration, driver, duration)
}

fn run_motion(
    runtime: &tokio::runtime::Runtime,
    configuration: Configuration,
    driver: Arc<ExternalDriver>,
    duration: Duration,
) -> Result<()> {
    let team = Team::motion_test(runtime.handle().clone(), configuration, driver);
    let (_app, physics) = headless::scene(&team, false);
    headless::run_for(physics, &team, duration)
}
