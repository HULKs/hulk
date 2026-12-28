use super::{Command, Control, Start, inspection::Observations};
use crate::{
    bevy_mujoco::SimulationMode, headless::Session, setup::Settings, simulation::Speed, team::Team,
};
use color_eyre::{
    Result,
    eyre::{bail, ensure, eyre},
};
use game_controller_core::types::Side;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

// Bootstrap is synchronous and takes an atomic flag. Later commands can also
// be waiting for an asynchronous ROS-Z update while the clock is paused.
#[derive(Clone, Default)]
struct Interrupt {
    startup: Arc<AtomicBool>,
    token: CancellationToken,
}

impl Interrupt {
    fn cancel(&self) {
        self.startup.store(true, Ordering::Release);
        self.token.cancel();
    }
}

// Bevy stays on this thread. The reader can interrupt a running advance or startup
// without asking the simulation to service a second command concurrently.
pub(super) fn run(runtime: &Runtime, repository_root: Option<PathBuf>) -> Result<()> {
    let (sender, commands) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut active = Interrupt::default();
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if line.is_empty() {
                active.cancel();
                continue;
            }
            active = Interrupt::default();
            if sender.send((line, active.clone())).is_err() {
                break;
            }
        }
        active.cancel();
    });
    let mut commands = commands.into_iter();
    let Some((line, cancel)) = commands.next() else {
        return Ok(());
    };
    let Command::Start(args) = serde_json::from_str(&line)? else {
        bail!("Expected start")
    };
    let mut game = match Game::start(runtime, args, cancel.startup, repository_root) {
        Ok(game) => game,
        Err(error) => {
            crate::finish_recordings();
            return reply(Err(error));
        }
    };
    reply(Ok(json!(game.status())))?;
    for (line, cancel) in commands {
        let command = serde_json::from_str::<Command>(&line)?;
        if matches!(&command, Command::Control(c) if matches!(c.args.action, Control::Stop)) {
            return reply(game.finish());
        }
        reply(game.execute(command, &cancel.token))?;
    }
    game.finish()?;
    Ok(())
}

fn reply(result: Result<Value>) -> Result<()> {
    let value = result.unwrap_or_else(|error| json!({"error":format!("{error:#}")}));
    let mut out = io::stdout().lock();
    writeln!(out, "{value}")?;
    out.flush()?;
    Ok(())
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Status {
    state: &'static str,
    steps: u64,
    timestep_ns: String,
    simulation_time_ns: String,
    clock_origin_ns: String,
    speed: f64,
    revision: u64,
    robots: Vec<String>,
    #[serde(rename = "match")]
    game: Value,
    directory: PathBuf,
    record: bool,
    recordings: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    advanced_steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub(super) struct Game {
    observations: Observations,
    pub session: Session,
    pub revision: u64,
}

impl Game {
    fn start(
        runtime: &Runtime,
        args: Start,
        cancel: Arc<AtomicBool>,
        repository_root: Option<PathBuf>,
    ) -> Result<Self> {
        let defaults = Settings::default();
        let config = Settings {
            location: args.location.unwrap_or(defaults.location),
            robot_count: args.robots.unwrap_or(defaults.robot_count),
            opponent_count: args.opponents,
            profile: args.profile,
            ball: args.ball,
            competition: args.competition,
            mcap_enabled: args.record,
            ..defaults
        }
        .configuration(&crate::Paths::discover(repository_root)?, None)?;
        let team = runtime.block_on(Team::new_cancellable(
            runtime.handle().clone(),
            config,
            cancel,
        ))?;
        let session = Session::new(team)?;
        Ok(Self {
            session,
            revision: 0,
            observations: Observations::default(),
        })
    }

    fn finish(mut self) -> Result<Value> {
        self.session.physics().lock().mode = SimulationMode::Paused;
        let mut status = self.status();
        let failure = self.session.worker.poll();
        // A retried player can have a different directory from its namespace.
        // Keep only paths here so dropping the session can drain every recorder.
        let summaries: Vec<_> = self
            .session
            .team
            .members()
            .into_iter()
            .filter_map(|member| {
                let (directory, _) = member.io.recording_status()?;
                Some((member.id.to_string(), directory.join("finished.json")))
            })
            .collect();
        drop(self);
        let mut errors = crate::finish_recordings();
        errors.extend(failure);
        for (robot, path) in summaries {
            let summary =
                std::fs::read(&path).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?));
            match summary {
                Ok(summary) => {
                    status.recordings.insert(robot, summary);
                }
                Err(error) => errors.push(format!("{}: {error}", path.display())),
            }
        }
        status.state = "stopped";
        if !errors.is_empty() {
            status.error = Some(errors.join(", "));
        }
        Ok(json!(status))
    }

    pub fn status(&self) -> Status {
        let session = &self.session;
        let world = session.physics().lock();
        let steps = session.steps();
        let members = session.team.members();
        let engine = session.team.referee().unwrap().engine.lock().unwrap();
        let game = engine.core.get_game(false);
        Status {
            state: if world.mode == SimulationMode::Paused {
                "paused"
            } else {
                "running"
            },
            steps,
            timestep_ns: session.timestep.as_nanos().to_string(),
            simulation_time_ns: (session.timestep.as_nanos() * u128::from(steps)).to_string(),
            clock_origin_ns: session.origin.as_nanos().to_string(),
            speed: session.worker.speed().factor(),
            revision: self.revision,
            robots: members.iter().map(|m| m.id.to_string()).collect(),
            game: json!({
                "state": game.state,
                "phase": game.phase,
                "stopped": game.stopped,
                "set_play": game.set_play,
                "score": {
                    "hulks": game.teams[Side::Home].score,
                    "opponents": game.teams[Side::Away].score,
                },
            }),
            directory: session.team.recording_directory().to_owned(),
            record: session.team.configuration().mcap_enabled.unwrap_or(false),
            recordings: members
                .iter()
                .map(|m| {
                    let warning = m.io.recording_status().and_then(|(_, error)| error);
                    (
                        m.id.to_string(),
                        json!({"mcap_enabled": m.io.mcap_enabled(), "warning": warning}),
                    )
                })
                .collect(),
            advanced_steps: None,
            stop_reason: None,
            error: None,
        }
    }

    fn execute(&mut self, command: Command, cancel: &CancellationToken) -> Result<Value> {
        self.session.check()?;
        match command {
            Command::Start(_) => bail!("Already started"),
            Command::Status(_) => Ok(json!(self.status())),
            Command::Control(c) => {
                match c.args.action {
                    Control::Pause => self.session.physics().lock().mode = SimulationMode::Paused,
                    Control::Resume => self.session.physics().lock().mode = SimulationMode::Running,
                    Control::SetSpeed { factor } => self.session.worker.set_speed(
                        Speed::ALL
                            .into_iter()
                            .find(|s| s.factor() == factor)
                            .ok_or_else(|| eyre!("Unsupported playback speed"))?,
                    ),
                    Control::Advance { steps, timeout_ms } => {
                        ensure!(
                            steps <= 1_000_000,
                            "Advance at most one million steps at once"
                        );
                        let timeout = timeout_ms.unwrap_or(30_000);
                        ensure!(
                            (1..=60_000).contains(&timeout),
                            "Timeout must be 1–60000 ms"
                        );
                        let deadline = Instant::now() + Duration::from_millis(timeout);
                        let completed = self.session.advance(steps, || {
                            cancel.is_cancelled() || Instant::now() >= deadline
                        })?;
                        let mut result = self.status();
                        result.advanced_steps = Some(completed);
                        result.stop_reason = Some(if completed == steps {
                            "steps_reached"
                        } else if Instant::now() >= deadline {
                            "timeout"
                        } else {
                            "interrupted"
                        });
                        return Ok(json!(result));
                    }
                    Control::Stop => unreachable!(),
                }
                Ok(json!(self.status()))
            }
            Command::Scene(_) => self.scene(),
            Command::Edit(c) => self.edit(c.args.action),
            Command::Input(c) => self.input(c.args.action, cancel),
            other => self.session.team.runtime().block_on(async {
                let writing = matches!(other, Command::ParameterWrite(_));
                // Once dispatched, a parameter write may commit. Drain its response
                // so a retry can recover the actual revision.
                tokio::select! {
                    _ = cancel.cancelled(), if !writing => bail!("ROS-Z request interrupted"),
                    result = self.observations.execute(&self.session, other) => result,
                    _ = tokio::time::sleep(Duration::from_secs(8)) => {
                        if writing {
                            bail!("Write timed out. Read the parameter revision before retrying.")
                        }
                        bail!("ROS-Z query timed out")
                    }
                }
            }),
        }
    }
}
