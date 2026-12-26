use super::{HulkDriver, startup::Startup};
use crate::{observations::Frame, simulated_sdk::Control};
use std::{
    sync::{Arc, atomic::AtomicBool},
    thread,
};
use tokio::sync::watch;

// At most one sample per robot may be in flight. Publication overlaps the next
// physics tick, with a barrier before camera frames and before the next sample.
// Custom controls require a fresh actuator packet before each physics tick.
struct SensorPublication {
    io: Arc<HulkDriver>,
    observation: crate::robot_io::Observation,
    time: ros_z::time::Time,
    completed: std::sync::mpsc::SyncSender<Result<(), String>>,
}

pub(crate) struct ObservationWorkers {
    sender: Option<crossbeam_channel::Sender<SensorPublication>>,
    workers: Vec<thread::JoinHandle<()>>,
}
impl ObservationWorkers {
    pub(crate) fn new(count: usize) -> std::io::Result<Self> {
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
                        // The cycle keeps the driver alive until completion. Release the
                        // worker's copy first, so the pool can never join its own thread.
                        drop(sample.io);
                        let _ = sample.completed.send(result);
                    }
                })?;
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
pub(crate) struct HulkCycle {
    frame: Option<Frame>,
    command_sequence: u64,
    startup: Option<Startup>,
    io: Arc<HulkDriver>,
    completed: std::sync::mpsc::SyncSender<Result<(), String>>,
    completion: std::sync::mpsc::Receiver<Result<(), String>>,
    pending: bool,
}
impl HulkCycle {
    pub(crate) fn new(io: Arc<HulkDriver>) -> Self {
        let (completed, completion) = std::sync::mpsc::sync_channel(1);
        Self {
            io,
            completed,
            completion,
            command_sequence: 0,
            startup: None,
            pending: false,
            frame: None,
        }
    }

    pub(crate) fn reset(&mut self, _away: bool) -> Result<(), String> {
        self.finish_publication()?;
        self.frame = None;
        self.startup = Some(Startup::reset(&self.io)?);
        Ok(())
    }

    pub(crate) fn starting(&self) -> bool {
        self.startup.is_some()
    }

    pub(crate) fn finish_step(
        &mut self,
        stopped: &AtomicBool,
    ) -> Result<watch::Ref<'_, Control>, String> {
        self.io
            .finish_actuator_cycle(self.command_sequence, stopped)?;
        if let Some(startup) = &mut self.startup
            && startup.advance(&self.io)?
        {
            self.startup = None;
        }
        let control = self.io.actuator_control_ref();
        self.command_sequence = control.command_sequence();
        Ok(control)
    }

    pub(crate) fn capture(
        &mut self,
        scene: crate::observations::CameraScene<'_>,
        time: ros_z::time::Time,
        sequence: u64,
        epoch: u64,
    ) {
        let field = scene.field.dimensions;
        let detections = self
            .io
            .needs_detections()
            .then(|| crate::observations::native(scene.detections()));
        self.frame = Some(Frame {
            time,
            sequence,
            epoch,
            sample: scene.sample.clone(),
            balls: scene.balls.to_vec(),
            robots: scene.others().cloned().collect(),
            detections,
            field,
        });
    }

    pub(crate) fn publish_frame(&mut self) {
        if let Some(frame) = self.frame.take() {
            self.io.frames.send_replace(Some(frame));
        }
    }

    pub(crate) fn begin_step(
        &mut self,
        observation: crate::robot_io::Observation,
        time: ros_z::time::Time,
        _advancing: bool,
    ) -> Result<(), String> {
        if self.pending {
            return Err("Previous sensor publication has not completed".into());
        }
        self.io
            .workers
            .sender
            .as_ref()
            .unwrap()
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
    pub(crate) fn finish_publication(&mut self) -> Result<(), String> {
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
impl Drop for HulkCycle {
    fn drop(&mut self) {
        let _ = self.finish_publication();
    }
}
