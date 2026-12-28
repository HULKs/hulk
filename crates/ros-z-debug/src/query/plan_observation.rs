use super::{
    CursorHandle,
    plan::{Evaluation, State},
};
use ros_z::time::Time;
use std::sync::Arc;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct PlanSnapshot {
    pub revision: u64,
    pub evaluation: Arc<Evaluation>,
}

/// Status is derived on demand, without retaining a second result representation.
#[derive(Clone, Debug)]
pub struct PlanStatus {
    pub current: bool,
    pub snapshot: Arc<PlanSnapshot>,
}

struct ReadSnapshot {
    read: Box<dyn Fn() -> Arc<PlanSnapshot> + Send + Sync>,
    cancel: CancellationToken,
}

impl Drop for ReadSnapshot {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Clone)]
pub struct PlanObservation {
    pub(crate) cursor: CursorHandle,
    updates: watch::Receiver<u64>,
    read: Arc<ReadSnapshot>,
}

impl PlanObservation {
    /// Construct an observation backed by an immutable-snapshot reader.
    /// Notify `updates` after changing results; stamp snapshots with the cursor
    /// revision captured before evaluation, so seeks invalidate obsolete work.
    /// Producers should stop when [`Self::cancellation_token`] is cancelled.
    pub fn new(
        cursor: CursorHandle,
        read: impl Fn() -> Arc<PlanSnapshot> + Send + Sync + 'static,
        updates: watch::Receiver<u64>,
    ) -> Self {
        Self {
            cursor,
            updates,
            read: Arc::new(ReadSnapshot {
                read: Box::new(read),
                cancel: CancellationToken::new(),
            }),
        }
    }

    /// Cancelled when the last observation is dropped, even if update receivers remain.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.read.cancel.clone()
    }

    pub fn snapshot(&self) -> Arc<PlanSnapshot> {
        (self.read.read)()
    }

    pub fn status(&self) -> PlanStatus {
        let snapshot = self.snapshot();
        PlanStatus {
            current: self.is_current(&snapshot),
            snapshot,
        }
    }

    pub fn is_current(&self, snapshot: &PlanSnapshot) -> bool {
        snapshot.revision == self.cursor.position().revision
    }

    /// Notifications invalidate the last read. Live evaluates on demand while
    /// ingestion and index maintenance continue independently in the background.
    pub fn subscribe_updates(&self) -> watch::Receiver<u64> {
        self.updates.clone()
    }

    pub(crate) fn channel(cursor: CursorHandle) -> (Self, PlanSender) {
        let (sender, receiver) = watch::channel(Arc::new(PlanSnapshot {
            revision: cursor.position().revision,
            evaluation: Arc::new(Evaluation::unresolved(Time::zero(), State::Pending)),
        }));
        let (updates_sender, updates) = watch::channel(0);
        (
            Self::new(cursor, move || receiver.borrow().clone(), updates),
            PlanSender {
                sender,
                updates: updates_sender,
            },
        )
    }
}

pub(crate) struct PlanSender {
    sender: watch::Sender<Arc<PlanSnapshot>>,
    updates: watch::Sender<u64>,
}

impl PlanSender {
    pub fn notify(&self) {
        self.updates
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    pub fn send_replace(&self, value: Arc<PlanSnapshot>) {
        self.sender.send_replace(value);
        self.notify();
    }

    pub fn borrow(&self) -> watch::Ref<'_, Arc<PlanSnapshot>> {
        self.sender.borrow()
    }

    pub async fn closed(&self) {
        self.sender.closed().await;
    }
}
