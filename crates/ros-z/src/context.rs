use std::{
    env::{self, VarError},
    path::PathBuf,
    sync::{Arc, atomic::AtomicUsize},
};

use crate::dynamic::schema_service::LocalSchemas;
use tracing::debug;
use zenoh::{Session, Wait};

use crate::{
    Result, entity::normalize_node_namespace, error::ConfigError, graph::Graph, node::NodeBuilder,
    session_config, time::Clock, topic_name::validate_namespace,
};

#[derive(Debug, Default)]
pub struct GlobalCounter(AtomicUsize);

impl GlobalCounter {
    pub fn increment(&self) -> usize {
        self.0.fetch_add(1, std::sync::atomic::Ordering::AcqRel)
    }
}

/// Parameter-related startup inputs carried from the context builder into nodes.
///
/// These are intentionally plain values so external crates can build richer
/// subsystems on top of `ros-z` without creating dependency cycles back into the
/// core crate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeParameterInputs {
    pub parameter_layers: Vec<PathBuf>,
}

#[derive(Default)]
pub struct ContextBuilder {
    namespace: Option<String>,
    zenoh_config: zenoh::Config,
    enable_logging: bool,
    clock: Option<Clock>,
    runtime_parameter_inputs: RuntimeParameterInputs,
}

impl ContextBuilder {
    /// A loopback-only session in the root namespace, independent of discovery and environment.
    pub fn isolated_for_test() -> Self {
        Self::default()
            .with_zenoh_config(session_config::isolated_config())
            .with_namespace("/")
    }

    /// Set the default namespace inherited by nodes created from this context.
    pub fn with_namespace(mut self, namespace: impl AsRef<str>) -> Self {
        self.namespace = Some(normalize_node_namespace(namespace.as_ref()));
        self
    }

    /// Replace the native default with the complete configuration to pass to `zenoh::open`.
    /// The builder neither loads transport configuration from the environment nor merges settings.
    ///
    /// # Example
    /// ```
    /// use ros_z::context::ContextBuilder;
    ///
    /// # async fn example() -> zenoh::Result<()> {
    /// let mut custom_config = zenoh::Config::default();
    /// custom_config.insert_json5("scouting/multicast/enabled", "false")?;
    /// let context = ContextBuilder::default()
    ///     .with_zenoh_config(custom_config)
    ///     .build()
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn with_zenoh_config(mut self, config: zenoh::Config) -> Self {
        self.zenoh_config = config;
        self
    }

    /// Enable Zenoh logging initialization with default level "error"
    pub fn with_logging_enabled(mut self) -> Self {
        self.enable_logging = true;
        self
    }

    /// Inject a pre-configured clock.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Append one parameter layer used by external parameter subsystems.
    pub fn with_parameter_layer<P: Into<PathBuf>>(mut self, path: P) -> Self {
        self.runtime_parameter_inputs
            .parameter_layers
            .push(path.into());
        self
    }

    /// Replace the active parameter layers used by external parameter subsystems.
    pub fn with_parameter_layers<I, P>(mut self, layers: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.runtime_parameter_inputs.parameter_layers =
            layers.into_iter().map(Into::into).collect();
        self
    }

    #[tracing::instrument(name = "ctx_build", skip(self))]
    pub async fn build(self) -> Result<Context> {
        let namespace = resolve_namespace(self.namespace, env::var("ROS_Z_NAMESPACE"))?;
        if self.enable_logging {
            zenoh::init_log_from_env_or("error");
        }

        let session = zenoh::open(self.zenoh_config).await.map_err(|_| {
            crate::Error::zenoh(
                "open Zenoh session",
                "check the configured endpoints, credentials and transport settings".into(),
            )
        })?;
        debug!("[CTX] Zenoh session opened: zid={}", session.zid());

        let graph = Arc::new(Graph::new(&session).await?);

        Ok(Context {
            local_schemas: None,
            session,
            counter: Arc::new(GlobalCounter::default()),
            namespace,
            graph,
            clock: self.clock.unwrap_or_default(),
            runtime_parameter_inputs: self.runtime_parameter_inputs,
        })
    }
}

fn resolve_namespace(
    explicit: Option<String>,
    environment: std::result::Result<String, VarError>,
) -> Result<String> {
    if let Some(namespace) = explicit {
        return Ok(namespace);
    }
    match environment {
        Ok(value) => {
            let namespace = normalize_node_namespace(&value);
            validate_namespace(&namespace).map_err(|_| ConfigError::InvalidNamespaceEnv)?;
            Ok(namespace)
        }
        Err(VarError::NotPresent) => Ok(String::new()),
        Err(VarError::NotUnicode(_)) => Err(ConfigError::InvalidNamespaceEnv.into()),
    }
}

/// A live ros-z context backed by an open Zenoh session.
///
/// `Context` is the root object for all ros-z communication. Create one with
/// [`ContextBuilder`] and use it to create [`Node`](crate::node::Node)s.
///
/// # Example
///
/// ```rust,ignore
/// use ros_z::prelude::*;
///
/// let context = ContextBuilder::default().build().await?;
/// let node = context.create_node("my_node").build().await?;
/// ```
#[derive(Clone)]
pub struct Context {
    local_schemas: Option<LocalSchemas>,
    pub(crate) session: Session,
    // Global counter for the participants
    counter: Arc<GlobalCounter>,
    namespace: String,
    graph: Arc<Graph>,
    pub(crate) clock: Clock,
    runtime_parameter_inputs: RuntimeParameterInputs,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

impl Context {
    /// Keep the schema registries of subsequent nodes for offline readers.
    /// Enable before cloning the context or creating the publishing nodes.
    pub fn retain_local_schemas(&mut self) -> LocalSchemas {
        self.local_schemas.get_or_insert_default().clone()
    }

    /// Call `.build().await` on the returned [`NodeBuilder`] to
    /// produce the node.
    pub fn create_node<S: AsRef<str>>(&self, name: S) -> NodeBuilder {
        NodeBuilder {
            name: name.as_ref().to_owned(),
            namespace: self.namespace.clone(),
            session: self.session.clone(),
            counter: self.counter.clone(),
            graph: self.graph.clone(),
            clock: self.clock.clone(),
            runtime_parameter_inputs: self.runtime_parameter_inputs.clone(),
            enable_schema_service: true,
            local_schemas: self.local_schemas.clone(),
        }
    }

    /// Close the underlying Zenoh session, releasing all network resources.
    ///
    /// After calling `shutdown`, all nodes, publishers, subscribers, and
    /// service clients/servers created from this context become invalid.
    pub fn shutdown(&self) -> Result<()> {
        self.session
            .close()
            .wait()
            .map_err(|source| crate::Error::zenoh("close Zenoh session", source))
    }

    /// Get a reference to the Zenoh session for advanced use cases. For most uses, this should not
    /// be necessary.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Get a reference to the graph for setting up event callbacks
    pub fn graph(&self) -> &Arc<Graph> {
        &self.graph
    }

    /// Access the context clock used by nodes and runtime helpers.
    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// Access parameter-related startup inputs carried by this context.
    pub fn runtime_parameter_inputs(&self) -> &RuntimeParameterInputs {
        &self.runtime_parameter_inputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_env_only_applies_without_an_explicit_context_namespace() {
        let inherited = resolve_namespace(None, Ok("/robot/42".to_string())).unwrap();
        assert_eq!(inherited, "/robot/42");
        assert!(resolve_namespace(None, Ok("/invalid/*".into())).is_err());
        assert_eq!(
            resolve_namespace(None, Err(VarError::NotPresent)).unwrap(),
            ""
        );
        for root in ["", "/"] {
            let explicit = ContextBuilder::default().with_namespace(root).namespace;
            assert_eq!(
                resolve_namespace(explicit.clone(), Ok("/from-env".into())).unwrap(),
                ""
            );
            assert_eq!(
                resolve_namespace(explicit, Ok("/invalid/*".into())).unwrap(),
                ""
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn node_namespace_overrides_the_context_namespace_even_at_root() {
        let context = ContextBuilder::isolated_for_test()
            .with_namespace("/context")
            .build()
            .await
            .unwrap();
        for (explicit, expected) in [
            (None, "/context"),
            (Some("/node"), "/node"),
            (Some("/"), ""),
        ] {
            let mut builder = context.create_node("namespaced");
            if let Some(namespace) = explicit {
                builder = builder.with_namespace(namespace);
            }
            assert_eq!(builder.build().await.unwrap().namespace(), expected);
        }
        context.shutdown().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn native_config_reaches_the_session_including_private_plugin_fields() {
        let builder = ContextBuilder::default();
        assert_eq!(
            builder.zenoh_config.to_string(),
            zenoh::Config::default().to_string()
        );

        let mut config = session_config::isolated_config();
        config
            .insert_json5("timestamping/enabled", "false")
            .unwrap();
        config
            .insert_json5("plugins/demo", "{private: {token: 'fixture'}}")
            .unwrap();
        let context = builder
            .with_namespace("/")
            .with_zenoh_config(config)
            .build()
            .await
            .unwrap();
        let config = context.session().config();
        assert!(!config.get_typed::<bool>("timestamping/enabled").unwrap());
        let plugin = config.get_plugin_config("demo").unwrap();
        assert_eq!(plugin["private"]["token"], "fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn context_uses_replaced_parameter_layers() {
        let context = ContextBuilder::isolated_for_test()
            .with_parameter_layer("./parameters/base")
            .with_parameter_layer("./parameters/robot")
            .with_parameter_layers(["./parameters/override"])
            .build()
            .await
            .unwrap();

        assert_eq!(
            context.runtime_parameter_inputs().parameter_layers,
            vec![PathBuf::from("./parameters/override")]
        );

        context.shutdown().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn node_uses_replaced_parameter_layers() {
        let context = ContextBuilder::isolated_for_test()
            .with_parameter_layer("./parameters/base")
            .build()
            .await
            .unwrap();

        let node = context
            .create_node("demo")
            .with_parameter_layer("./parameters/robot")
            .with_parameter_layers(["./parameters/override"])
            .build()
            .await
            .unwrap();

        assert_eq!(
            node.runtime_parameter_inputs().parameter_layers,
            vec![PathBuf::from("./parameters/override")]
        );

        context.shutdown().unwrap();
    }
}
