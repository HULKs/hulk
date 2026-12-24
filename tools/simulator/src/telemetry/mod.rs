//! Simulator-owned diagnostics. No robotics node needs to know about capture or recording.

mod recording;

use color_eyre::{Result, eyre::ensure};
use ros_z::{prelude::*, time::Clock};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ros_z::Message)]
#[serde(deny_unknown_fields)]
pub struct Parameters {
    pub mcap_enabled: bool,
    pub topics: Vec<String>,
    pub queue_capacity: usize,
}

#[derive(Clone, Default)]
pub struct Health(Arc<Mutex<Option<String>>>);
impl Health {
    pub fn error(&self, error: impl Into<String>) {
        self.0.lock().unwrap().get_or_insert_with(|| error.into());
    }
    pub fn get(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
}
pub struct RobotRuntime(Option<tokio::runtime::Runtime>);
impl RobotRuntime {
    pub fn new() -> Result<Self> {
        Ok(Self(Some(
            tokio::runtime::Builder::new_multi_thread()
                // CPU-heavy nodes use block_in_place; keep sensor callbacks on one worker.
                .worker_threads(1)
                .thread_name("simulator-robot")
                .enable_all()
                .build()?,
        )))
    }
    pub fn handle(&self) -> &tokio::runtime::Handle {
        self.0.as_ref().unwrap().handle()
    }
}
impl Drop for RobotRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}
pub struct Telemetry {
    recording: Option<recording::Recording>,
    health: Health,
    pub directory: PathBuf,
}
impl Telemetry {
    pub async fn start(
        directory: PathBuf,
        context: &mut Context,
        namespace: &str,
        layers: &[PathBuf],
        runtime: Arc<RobotRuntime>,
    ) -> Result<Self> {
        let node = Arc::new(context.create_node("simulator_recording").build().await?);
        let parameters = node.bind_parameter_as::<Parameters>("simulator_recording")?;
        let parameters = parameters.snapshot().typed().clone();
        ensure!(
            (1..=65536).contains(&parameters.queue_capacity),
            "queue_capacity must be 1 through 65536"
        );
        for (index, layer) in layers.iter().enumerate() {
            if !layer.is_dir() {
                continue;
            }
            let destination = directory.join("parameters").join(index.to_string());
            std::fs::create_dir_all(&destination)?;
            for entry in std::fs::read_dir(layer)? {
                let entry = entry?;
                if entry.path().extension().is_some_and(|e| e == "json5") {
                    std::fs::copy(entry.path(), destination.join(entry.file_name()))?;
                }
            }
        }
        let health = Health::default();
        let recording = if parameters.mcap_enabled {
            Some(
                recording::Recording::start(
                    context,
                    node,
                    namespace,
                    &directory,
                    &parameters,
                    health.clone(),
                    runtime,
                )
                .await?,
            )
        } else {
            None
        };
        Ok(Self {
            recording,
            health,
            directory,
        })
    }
    pub fn mcap_enabled(&self) -> bool {
        self.recording.is_some()
    }
    pub fn status(&self) -> Option<String> {
        if let Some(error) = self.health.get() {
            return Some(error);
        }
        if self
            .recording
            .as_ref()
            .is_some_and(|recording| recording.is_finished())
        {
            return Some("MCAP recording stopped unexpectedly".into());
        }
        let samples = self
            .recording
            .as_ref()
            .map_or(0, |recording| recording.dropped.load(Ordering::Relaxed));
        (samples > 0).then(|| format!("Dropped {samples} recording samples"))
    }
    // Record a failed join in its own summary. Only recorder errors belong to match shutdown.
    pub async fn finish(self, robot_error: Option<String>) -> Option<String> {
        let mcap_enabled = self.mcap_enabled();
        let dropped_samples = self
            .recording
            .as_ref()
            .map(|recording| recording.dropped.clone());
        if let Some(recording) = self.recording
            && let Err(error) = recording.finish().await
        {
            self.health.error(format!("MCAP finalization: {error:#}"));
        }
        let error = match (robot_error, self.health.get()) {
            (Some(robot), Some(recording)) => Some(format!("{robot}\n{recording}")),
            (robot, recording) => robot.or(recording),
        };
        let summary = serde_json::json!({
            "error": error,
            "mcap_enabled": mcap_enabled,
            "dropped_samples": dropped_samples.map_or(0, |dropped| dropped.load(Ordering::Relaxed)),
        });
        if let Err(error) = std::fs::write(
            self.directory.join("finished.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        ) {
            self.health
                .error(format!("Saving final recording status: {error}"));
        }
        self.health.get()
    }
}

pub fn session(configuration: &crate::Configuration, clock: &Clock) -> Result<PathBuf> {
    let root = std::env::var_os("SIMULATOR_RECORDING_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("logs/simulator"));
    std::fs::create_dir_all(&root)?;
    let directory = tempfile::Builder::new()
        .prefix(&format!("{}-", clock.now().as_nanos()))
        .tempdir_in(root)?
        .keep();
    std::fs::write(
        directory.join("session.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "profile": configuration.profile, "location": configuration.location,
            "initial_robot_count": configuration.robot_count, "initial_opponent_count": configuration.opponent_count,
            "model_directory": configuration.paths.model_directory, "simulation_start": clock.now().as_nanos(),
            "field": configuration.field, "referee": configuration.referee, "competition": configuration.competition,
            "mcap_enabled_override": configuration.mcap_enabled,
            "clock": "MCAP log_time is simulation time; publish_time preserves each publisher's clock",
        }))?,
    )?;
    Ok(directory)
}

pub fn robot_directory(session: &Path, namespace: &str) -> Result<PathBuf> {
    let namespace = namespace.trim_matches('/');
    let mut directory = session.join(namespace);
    std::fs::create_dir_all(directory.parent().unwrap())?;
    // A previous attempt at this player number may still be draining its recorder.
    // Claim the directory before writing even the first metadata file.
    let mut attempt = 1;
    loop {
        match std::fs::create_dir(&directory) {
            Ok(()) => return Ok(directory),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                attempt += 1;
                directory = session.join(format!("{namespace}-attempt-{attempt}"));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

static FINALIZERS: Mutex<Vec<std::thread::JoinHandle<Option<String>>>> = Mutex::new(Vec::new());
pub(crate) fn finalize(work: impl FnOnce() -> Option<String> + Send + 'static) {
    FINALIZERS.lock().unwrap().push(std::thread::spawn(work));
}
/// Wait for outstanding recording writers. Call off the UI thread after dropping the simulator.
pub fn finish_recordings() -> Vec<String> {
    let handles = std::mem::take(&mut *FINALIZERS.lock().unwrap());
    handles
        .into_iter()
        .filter_map(|handle| match handle.join() {
            Ok(error) => error,
            Err(_) => Some("Recording finalizer panicked".into()),
        })
        .collect()
}

#[cfg(test)]
mod tests;
