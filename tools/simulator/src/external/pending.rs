//! Wait for every player concurrently, then publish in roster order.
use std::{sync::Arc, time::Duration};

use color_eyre::Result;
use futures_util::future::try_join_all;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{ExternalDriver, Relaxed, StepReply};

/// Owned and drained exclusively by the physics thread, outside the world lock.
pub(super) struct PendingStep {
    driver: Arc<ExternalDriver>,
    task: JoinHandle<Result<Option<StepReply>>>,
}

impl PendingStep {
    pub(super) fn spawn(
        driver: &Arc<ExternalDriver>,
        work: impl Future<Output = Result<Option<StepReply>>> + Send + 'static,
    ) -> Self {
        Self {
            driver: driver.clone(),
            task: driver.runtime.spawn(work),
        }
    }

    async fn wait(&mut self) -> Result<Option<StepReply>, String> {
        let id = self.driver.id;
        (&mut self.task)
            .await
            .map_err(|e| format!("Player {id}: {e}"))?
            .map_err(|e| format!("Player {id}: {e:#}"))
    }
}

#[derive(Default)]
pub(crate) struct StepBatch(Vec<PendingStep>);

impl StepBatch {
    pub(crate) fn finish_external<'a>(
        &mut self,
        cycles: impl Iterator<Item = &'a mut super::ExternalCycle>,
        cancelled: &CancellationToken,
    ) -> Result<(), String> {
        let steps = &mut self.0;
        steps.extend(cycles.filter_map(super::ExternalCycle::pending_step));
        let Some(first) = steps.first() else {
            return Ok(());
        };
        let runtime = first.driver.runtime.clone();
        let replies = runtime.block_on(async {
            tokio::select! {
                biased;
                replies = try_join_all(steps.iter_mut().map(PendingStep::wait)) => replies,
                _ = async {
                    cancelled.cancelled().await;
                    // Let a healthy client finish its frame before sending Stop.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                } => Ok(Vec::new()),
            }
        })?;
        // Never let an earlier reply affect another player's inputs on this tick.
        for (step, reply) in steps.drain(..).zip(replies) {
            let Some(StepReply { control, packets }) = reply else {
                continue;
            };
            let driver = &step.driver;
            if let Some(packets) = packets {
                let game = driver
                    .game
                    .as_ref()
                    .ok_or("match output unavailable in motion test")?;
                game.output(&runtime, packets)
                    .map_err(|e| format!("Player {}: {e:#}", driver.id))?;
            }
            driver.control.send_replace(control);
        }
        Ok(())
    }
}

impl Drop for PendingStep {
    fn drop(&mut self) {
        if !self.task.is_finished() {
            // A partial frame cannot be followed by Stop. Release the session
            // lock before shutdown reaps the client, even on a peer failure.
            self.driver.interrupted.store(true, Relaxed);
            self.task.abort();
            let _ = self.driver.runtime.block_on(&mut self.task);
        }
    }
}
