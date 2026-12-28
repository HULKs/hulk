use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::replay::ReplaySession;
use color_eyre::{Result, eyre::Context as _};
use ros_z::{context::ContextBuilder, graph::Graph, node::Node, prelude::*};
use ros_z_debug::{
    TopicObserver, TopicObserverOptions,
    query::{Connection, Cursor, CursorHandle, Live, LiveRetention, RemoteMcap, TopicList},
};
use tokio::runtime::Handle;
use uuid::Uuid;

pub struct RobotBackend {
    runtime_handle: Handle,
    context: Arc<Context>,
    node: Arc<Node>,
    observer: TopicObserver,
    namespace: Mutex<String>,
    connection_generation: AtomicU64,
    replay: Mutex<ReplaySession>,
    connection: Mutex<Connection>,
    live: Arc<Live>,
    clock: Mutex<tokio_util::task::AbortOnDropHandle<()>>,
}

/// Live windows use wall time unless the selected namespace advertises a source clock.
/// A separate subscription avoids evaluating the clock against its own cursor.
fn follow_clock(
    runtime: &Handle,
    node: Arc<Node>,
    namespace: &str,
    cursor: CursorHandle,
) -> tokio_util::task::AbortOnDropHandle<()> {
    let topic = format!("{}/clock", namespace.trim_end_matches('/'));
    let task = runtime.spawn(async move {
        let subscription = node
            .subscriber::<ros_z::time::Time>(&topic)
            .qos(QosProfile {
                durability: ros_z::qos::QosDurability::TransientLocal,
                ..Default::default()
            })
            .build()
            .await;
        let subscriber = match subscription {
            Ok(subscriber) => subscriber,
            Err(error) => {
                log::warn!("Failed to subscribe to {topic}: {error}");
                return;
            }
        };
        let mut graph = node.graph().watch_revisions();
        // A plot can set its own cursor even when no source clock exists.
        let mut following = false;
        loop {
            tokio::select! {
                sample = subscriber.recv() => match sample {
                    Ok(time) => {
                        cursor.advance(time);
                        following = true;
                    }
                    Err(_) => break,
                },
                changed = graph.changed(), if following => {
                    if changed.is_none() { break; }
                    graph.mark_seen();
                    if node.graph().lock().publishers_on(&topic).next().is_none() {
                        cursor.set(Cursor::Live);
                        following = false;
                    }
                }
            }
        }
        if following {
            cursor.set(Cursor::Live);
        }
    });
    tokio_util::task::AbortOnDropHandle::new(task)
}

impl RobotBackend {
    #[cfg(test)]
    pub(crate) async fn isolated_for_test(
        runtime_handle: Handle,
        namespace: String,
    ) -> Result<Self> {
        Self::new(runtime_handle, namespace, ros_z::config::isolated_config()).await
    }

    pub(crate) async fn new(
        runtime_handle: Handle,
        namespace: String,
        config: zenoh::Config,
    ) -> Result<Self> {
        let context = Arc::new(
            ContextBuilder::default()
                .with_zenoh_config(config)
                .with_namespace("/_twix")
                .build()
                .await
                .wrap_err("failed to build ROS-Z context")?,
        );
        let node_name = twix_node_name();
        let node = Arc::new(
            context
                .create_node(node_name)
                .build()
                .await
                .wrap_err("failed to create Twix ROS-Z node")?,
        );
        let options = TopicObserverOptions::with_namespace(namespace.clone())
            .wrap_err("failed to configure initial Twix namespace")?;
        let observer = TopicObserver::new(Arc::clone(&node), options);
        let live = Arc::new(Live::new(Arc::clone(&node), LiveRetention::default()));
        let connection = Connection {
            backend: live.clone(),
            cursor: CursorHandle::new(Cursor::Live),
        };
        observer.set_backend(connection.clone());
        let clock = Mutex::new(follow_clock(
            &runtime_handle,
            node.clone(),
            &namespace,
            connection.cursor.clone(),
        ));

        Ok(Self {
            runtime_handle,
            context,
            node,
            observer,
            namespace: Mutex::new(namespace),
            connection_generation: AtomicU64::new(0),
            replay: Mutex::new(Default::default()),
            connection: Mutex::new(connection),
            live,
            clock,
        })
    }

    pub fn runtime_handle(&self) -> &Handle {
        &self.runtime_handle
    }

    pub fn node(&self) -> Arc<Node> {
        self.node.clone()
    }

    pub fn graph(&self) -> &Graph {
        self.context.graph().as_ref()
    }

    pub fn observer(&self) -> &TopicObserver {
        &self.observer
    }

    pub fn query_connection(&self) -> Connection {
        self.connection.lock().expect("connection mutex").clone()
    }

    pub fn topics(&self) -> TopicList {
        self.connection
            .lock()
            .expect("connection mutex")
            .backend
            .topics()
    }

    pub fn use_recording(&self, remote: Arc<RemoteMcap>, cursor: CursorHandle) {
        self.set_connection(Connection {
            backend: remote,
            cursor,
        });
    }

    pub fn use_live(&self) {
        let cursor = CursorHandle::new(Cursor::Live);
        *self.clock.lock().unwrap() = follow_clock(
            &self.runtime_handle,
            self.node.clone(),
            &self.namespace(),
            cursor.clone(),
        );
        self.set_connection(Connection {
            backend: self.live.clone(),
            cursor,
        });
    }

    fn set_connection(&self, connection: Connection) {
        self.observer.set_backend(connection.clone());
        let mut current = self.connection.lock().expect("connection mutex");
        *current = connection;
        self.connection_generation.fetch_add(1, Ordering::Relaxed);
    }

    pub fn namespace(&self) -> String {
        self.namespace
            .lock()
            .expect("namespace mutex should not be poisoned")
            .clone()
    }

    pub fn namespaces(&self) -> Vec<String> {
        let graph = self.graph().lock();
        graph
            .nodes()
            .map(|node| node.namespace.trim_matches('/'))
            .filter(|namespace| *namespace != "_twix")
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|namespace| format!("/{namespace}"))
            .collect()
    }

    pub fn set_namespace(&self, namespace: String) -> Result<()> {
        self.observer
            .set_namespace(namespace.clone())
            .wrap_err("failed to set Twix target namespace")?;
        *self
            .namespace
            .lock()
            .expect("namespace mutex should not be poisoned") = namespace;
        Ok(())
    }

    /// Connection replacements and cursor seeks independently invalidate presentation state.
    pub fn presentation_identity(&self) -> (u64, u64) {
        let connection = self.connection.lock().expect("connection mutex");
        (
            self.connection_generation.load(Ordering::Relaxed),
            connection.cursor.position().revision,
        )
    }

    pub fn replay(&self) -> MutexGuard<'_, ReplaySession> {
        self.replay
            .lock()
            .expect("replay mutex should not be poisoned")
    }
}

impl Drop for RobotBackend {
    fn drop(&mut self) {
        if let Err(error) = self.context.shutdown() {
            log::error!("failed to shut down ROS-Z context: {error:#}");
        }
    }
}

fn twix_node_name() -> String {
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown-host".to_string());
    let host = sanitize_node_component(&host);
    let id = Uuid::new_v4().simple().to_string();
    let short_id = &id[..8];
    format!("twix_{short_id}_{host}")
}

fn sanitize_node_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect();

    if sanitized.is_empty() {
        "unknown-host".to_string()
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn backend_keeps_its_namespace_separate_from_target_and_environment() {
        const CHILD: &str = "TWIX_NAMESPACE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let backend = RobotBackend::isolated_for_test(Handle::current(), "/target".into())
                .await
                .unwrap();
            assert_eq!(backend.node().namespace(), "/_twix");
            assert_eq!(backend.namespace(), "/target");
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "backend::tests::backend_keeps_its_namespace_separate_from_target_and_environment",
            ])
            .env(CHILD, "1")
            .env("ROS_Z_NAMESPACE", "/invalid/*")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn connection_replacements_have_distinct_presentation_identities_at_revision_zero() {
        let backend = RobotBackend::isolated_for_test(Handle::current(), "/".into())
            .await
            .unwrap();
        let initial = backend.presentation_identity();
        assert_eq!(initial.1, 0);

        backend.set_connection(Connection {
            backend: Arc::new(Live::new(backend.node(), LiveRetention::default())),
            cursor: CursorHandle::new(Cursor::Live),
        });
        let replacement = backend.presentation_identity();
        assert_eq!(replacement.1, 0);
        assert_ne!(replacement.0, initial.0);

        backend.use_live();
        let live = backend.presentation_identity();
        assert_eq!(live.1, 0);
        assert_ne!(live.0, replacement.0);
        assert_ne!(live.0, initial.0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_cursor_follows_the_selected_clock_until_it_disconnects() {
        use ros_z::time::Time;
        use std::time::Duration;

        let backend =
            RobotBackend::isolated_for_test(tokio::runtime::Handle::current(), "/unused".into())
                .await
                .unwrap();
        let node = backend.node();
        let time = Time::from_nanos(42);
        let qos = QosProfile {
            durability: ros_z::qos::QosDurability::TransientLocal,
            ..Default::default()
        };
        let clock = node
            .publisher::<Time>("/player/clock")
            .qos(qos)
            .build()
            .await
            .unwrap();
        clock.publish(time, &time).await.unwrap();
        backend.set_namespace("/player".into()).unwrap();
        backend.use_live();
        let mut position = backend.query_connection().cursor.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            position
                .wait_for(|p| p.cursor == Cursor::At(time))
                .await
                .unwrap();
            drop(clock);
            position
                .wait_for(|p| p.cursor == Cursor::Live)
                .await
                .unwrap();
        })
        .await
        .unwrap();
        backend.set_namespace("/unused".into()).unwrap();
        backend.use_live();
        assert_eq!(
            backend.query_connection().cursor.position().cursor,
            Cursor::Live
        );
    }
}
