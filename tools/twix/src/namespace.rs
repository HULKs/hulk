//! Follow a single live selection publisher independently of the inspected namespace.
use eframe::egui::{Context, Ui};
use hulk_widgets::CompletionEdit;
use ros_z::{
    EndpointGlobalId,
    graph::GraphRevision,
    qos::{QosDurability, QosHistory, QosProfile},
};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use crate::backend::RobotBackend;

const TOPIC: &str = "/simulator/selected_namespace";

pub struct NamespaceSelector {
    editor: String,
    // Following is session-local. Do not replace the user's last manual target.
    pub saved: String,
    pinned: bool,
    revision: Option<GraphRevision>,
    subscription: Option<Subscription>,
}

struct Subscription {
    source: EndpointGlobalId,
    latest: watch::Receiver<Option<String>>,
    _task: AbortOnDropHandle<()>,
}

impl NamespaceSelector {
    pub fn new(namespace: String, pinned: bool) -> Self {
        Self {
            editor: namespace.clone(),
            saved: namespace,
            pinned,
            revision: None,
            subscription: None,
        }
    }

    fn refresh(&mut self, backend: &RobotBackend, context: &Context) {
        let graph = backend.graph();
        if self.pinned || self.revision == Some(graph.revision()) {
            return;
        }
        let source = {
            let graph = graph.lock();
            self.revision = Some(graph.revision());
            let mut publishers = graph.publishers_on(TOPIC);
            match (publishers.next(), publishers.next()) {
                (Some(publisher), None) => Some(EndpointGlobalId::from(publisher)),
                _ => None,
            }
        };
        // Drop the old sample on disconnect or ambiguity. A new subscription
        // retrieves the remaining publisher's retained selection, even if paused.
        if source != self.subscription.as_ref().map(|sub| sub.source) {
            self.subscription = source.map(|id| Subscription::new(backend, context.clone(), id));
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, backend: &RobotBackend, request_focus: bool) {
        self.refresh(backend, ui.ctx());
        ui.label("Namespace:");
        let namespaces = backend.namespaces();
        let response = ui
            .add(
                CompletionEdit::new(
                    ui.scope_id().with("namespace"),
                    &namespaces,
                    &mut self.editor,
                )
                .request_focus(request_focus),
            )
            .on_hover_text("Discovered namespaces. You can also enter a namespace manually.");
        let current = backend.namespace();
        let manual = response.changed() || (response.lost_focus() && self.editor != current);
        self.apply(backend, &namespaces, current, manual);
    }

    fn apply(
        &mut self,
        backend: &RobotBackend,
        namespaces: &[String],
        current: String,
        manual: bool,
    ) {
        if manual || self.editor != current || backend.replay().status.is_some() {
            // A pending click must not overwrite an edit or interrupt playback.
            if let Some(subscription) = &mut self.subscription {
                subscription.latest.mark_unchanged();
            }
            if !manual {
                return;
            }
        } else if let Some(target) = self
            .subscription
            .as_mut()
            .and_then(|sub| sub.take_selection(namespaces))
        {
            self.editor = target;
        }
        if self.editor != current
            && let Err(error) = backend.set_namespace(self.editor.clone())
        {
            log::error!("failed to set namespace: {error:#}");
            self.editor = current;
        } else if manual {
            self.saved.clone_from(&self.editor);
        }
    }
}

fn selection_qos() -> QosProfile {
    QosProfile {
        durability: QosDurability::TransientLocal,
        history: QosHistory::from_depth(1),
        ..Default::default()
    }
}

impl Subscription {
    fn take_selection(&mut self, namespaces: &[String]) -> Option<String> {
        if !self.latest.has_changed().unwrap_or(false) {
            return None;
        }
        let target = self.latest.borrow_and_update().clone()?;
        if !namespaces.contains(&target) {
            // The retained selection can arrive before the player's graph entry.
            self.latest.mark_changed();
            return None;
        }
        Some(target)
    }

    fn new(backend: &RobotBackend, context: Context, source: EndpointGlobalId) -> Self {
        let node = backend.node();
        let (sender, latest) = watch::channel(None);
        let task = backend.runtime_handle().spawn(async move {
            let subscriber = node
                .subscriber::<String>(TOPIC)
                .qos(selection_qos())
                .build()
                .await;
            let subscriber = match subscriber {
                Ok(subscriber) => subscriber,
                Err(error) => {
                    log::warn!("Failed to subscribe to {TOPIC}: {error}");
                    return;
                }
            };
            while let Ok(sample) = subscriber.recv_with_metadata().await {
                if sample.source_global_id == source {
                    sender.send_replace(Some(sample.message));
                    context.request_repaint();
                }
            }
        });
        Self {
            source,
            latest,
            _task: AbortOnDropHandle::new(task),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::{runtime::Handle, time::timeout};

    async fn wait_for_selection(selector: &NamespaceSelector, expected: &str) {
        let mut latest = selector.subscription.as_ref().unwrap().latest.clone();
        timeout(Duration::from_secs(5), latest.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.borrow().as_deref(), Some(expected));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resumes_from_the_only_remaining_publisher() -> color_eyre::Result<()> {
        let backend = RobotBackend::isolated_for_test(Handle::current(), "/saved".into()).await?;
        let node = backend.node();
        let context = Context::default();
        let mut selector = NamespaceSelector::new(backend.namespace(), false);
        let namespaces = ["/hulks/1".into(), "/opponents/2".into()];
        selector.refresh(&backend, &context);
        assert!(selector.subscription.is_none());

        let publisher = || node.publisher::<String>(TOPIC).qos(selection_qos()).build();
        let first = publisher().await?;
        first.publish(node.clock().now(), &namespaces[0]).await?;
        selector.refresh(&backend, &context);
        wait_for_selection(&selector, &namespaces[0]).await;
        selector.apply(&backend, &namespaces, backend.namespace(), false);
        assert_eq!(backend.namespace(), namespaces[0]);
        assert_eq!(selector.saved, "/saved");

        let second = publisher().await?;
        second.publish(node.clock().now(), &namespaces[1]).await?;
        selector.refresh(&backend, &context);
        assert!(selector.subscription.is_none());
        selector.apply(&backend, &namespaces, backend.namespace(), false);
        assert_eq!(backend.namespace(), namespaces[0]);

        drop(first);
        selector.refresh(&backend, &context);
        wait_for_selection(&selector, &namespaces[1]).await;
        selector.apply(&backend, &namespaces, backend.namespace(), false);
        assert_eq!(backend.namespace(), namespaces[1]);

        drop(second);
        selector.refresh(&backend, &context);
        assert!(selector.subscription.is_none());
        assert_eq!(backend.namespace(), namespaces[1]);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn manual_namespace_lasts_until_the_next_click() -> color_eyre::Result<()> {
        let backend = RobotBackend::isolated_for_test(Handle::current(), "/saved".into()).await?;
        let node = backend.node();
        let publisher = node
            .publisher::<String>(TOPIC)
            .qos(selection_qos())
            .build()
            .await?;
        let namespaces = ["/hulks/2".into(), "/hulks/1".into()];
        let click = || publisher.publish(node.clock().now(), &namespaces[0]);
        click().await?;

        let context = Context::default();
        let mut pinned = NamespaceSelector::new(backend.namespace(), true);
        pinned.refresh(&backend, &context);
        assert!(pinned.subscription.is_none());

        let mut selector = NamespaceSelector::new(backend.namespace(), false);
        selector.refresh(&backend, &context);
        wait_for_selection(&selector, &namespaces[0]).await;
        selector.apply(&backend, &[], backend.namespace(), false);
        assert_eq!(backend.namespace(), "/saved");
        selector.apply(&backend, &namespaces, backend.namespace(), false);
        assert_eq!(backend.namespace(), namespaces[0]);

        selector.editor = namespaces[1].clone();
        selector.apply(&backend, &namespaces, backend.namespace(), true);
        selector.apply(&backend, &namespaces, backend.namespace(), false);
        assert_eq!(backend.namespace(), namespaces[1]);

        // A click on the same simulated player is a new selection.
        click().await?;
        wait_for_selection(&selector, &namespaces[0]).await;
        selector.apply(&backend, &namespaces, backend.namespace(), false);
        assert_eq!(backend.namespace(), namespaces[0]);
        assert_eq!(selector.saved, namespaces[1]);

        click().await?;
        wait_for_selection(&selector, &namespaces[0]).await;
        selector.editor = namespaces[1].clone();
        selector.apply(&backend, &namespaces, backend.namespace(), false);
        assert_eq!(selector.editor, namespaces[1]);
        assert_eq!(backend.namespace(), namespaces[0]);
        selector.apply(&backend, &namespaces, backend.namespace(), true);
        selector.apply(&backend, &namespaces, backend.namespace(), false);
        assert_eq!(backend.namespace(), namespaces[1]);
        Ok(())
    }
}
