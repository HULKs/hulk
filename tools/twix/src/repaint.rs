use std::sync::Arc;

use eframe::egui::{Context, Ui};
use ros_z::dynamic::DynamicPayload;
use ros_z_debug::{
    SampleRecord,
    query::{self, DynamicObservation, PlanObservation},
};
use tokio::{sync::watch, task::JoinHandle};

use crate::{
    backend::RobotBackend,
    panel::{PanelCreationContext, PanelUiContext},
};

pub trait ObservationContext {
    fn backend(&self) -> &Arc<RobotBackend>;
    fn egui_context(&self) -> Context;
}

impl ObservationContext for PanelCreationContext<'_> {
    fn backend(&self) -> &Arc<RobotBackend> {
        &self.backend
    }

    fn egui_context(&self) -> Context {
        self.egui_context.clone()
    }
}

impl ObservationContext for PanelUiContext<'_> {
    fn backend(&self) -> &Arc<RobotBackend> {
        self.backend
    }

    fn egui_context(&self) -> Context {
        self.egui_context.clone()
    }
}

pub struct ObservationRepaint {
    task: JoinHandle<()>,
}

impl ObservationRepaint {
    pub fn graph(backend: &RobotBackend, egui: Context) -> Self {
        let mut updates = backend.graph().watch_revisions();
        let task = backend.runtime_handle().spawn(async move {
            while updates.changed().await.is_some() {
                egui.request_repaint();
            }
        });

        Self { task }
    }

    fn watch<T: Send + Sync + 'static>(
        context: &impl ObservationContext,
        mut updates: watch::Receiver<T>,
    ) -> Self {
        let egui = context.egui_context();
        let task = context.backend().runtime_handle().spawn(async move {
            while updates.changed().await.is_ok() {
                egui.request_repaint();
            }
        });
        Self { task }
    }
}

impl Drop for ObservationRepaint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub trait RepaintOnUpdates {
    fn repaint_on_updates<C>(&self, context: &C) -> ObservationRepaint
    where
        C: ObservationContext;
}

impl RepaintOnUpdates for PlanObservation {
    fn repaint_on_updates<C: ObservationContext>(&self, context: &C) -> ObservationRepaint {
        ObservationRepaint::watch(context, self.subscribe_updates())
    }
}

#[derive(Default)]
pub(crate) struct LatestTopic {
    topic: String,
    namespace: String,
    identity: (u64, u64),
    observation: Option<Result<(DynamicObservation, ObservationRepaint), String>>,
}

impl LatestTopic {
    /// A seek clears panel history while the existing query follows the cursor.
    pub fn bind(&mut self, context: &impl ObservationContext, topic: &str) -> bool {
        let backend = context.backend();
        let namespace = backend.namespace();
        let identity = backend.presentation_identity();
        let previous = std::mem::replace(&mut self.identity, identity);
        if self.topic == topic && self.namespace == namespace && previous.0 == identity.0 {
            return previous.1 != identity.1;
        }
        self.topic = topic.to_owned();
        self.namespace = namespace;
        self.observation = (!topic.is_empty()).then(|| {
            let _runtime = backend.runtime_handle().enter();
            let observation = query::dynamic(topic)
                .latest()
                .observe(&backend.query_connection(), &self.namespace)
                .map_err(|error| error.to_string())?;
            let repaint = observation.raw().repaint_on_updates(context);
            Ok((observation, repaint))
        });
        true
    }

    pub fn latest(
        &mut self,
        ui: &mut Ui,
    ) -> Result<Option<Arc<SampleRecord<DynamicPayload>>>, String> {
        match &mut self.observation {
            None => Ok(None),
            Some(Err(error)) => Err(error.clone()),
            Some(Ok((observation, _))) => {
                let result = observation.snapshot();
                for message in observation.diagnostics() {
                    ui.colored_label(ui.visuals().warn_fg_color, message);
                }
                result
                    .map(|records| records.last().cloned())
                    .map_err(|error| error.to_string())
            }
        }
    }
}
