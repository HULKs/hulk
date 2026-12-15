use std::path::PathBuf;

use clap::Parser;
use color_eyre::eyre::{Result, eyre};

#[derive(Clone, Debug, Parser)]
pub(crate) struct Arguments {
    /// Robot name used as ROS-Z namespace, e.g. robot-01. Omit for root namespace.
    #[arg(long, conflicts_with = "namespace")]
    pub(crate) robot: Option<String>,

    /// Explicit ROS-Z namespace. Omit for root namespace.
    #[arg(long)]
    pub(crate) namespace: Option<String>,

    /// Connect as a client to this router instead of using a Zenoh configuration file.
    #[arg(long, conflicts_with = "config")]
    pub(crate) router: Option<String>,

    /// Native Zenoh session configuration file (default: ZENOH_CONFIG, if set).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
}

impl Arguments {
    pub(crate) fn namespace(&self) -> String {
        match (&self.namespace, &self.robot) {
            (Some(namespace), _) => normalize_namespace(namespace),
            (None, Some(robot)) => normalize_namespace(robot),
            (None, None) => "/".to_string(),
        }
    }

    pub(crate) fn zenoh_config(&self) -> Result<zenoh::Config> {
        if let Some(router) = &self.router {
            return zenoh::Config::from_deserializer(serde_json::json!({
                "mode": "client", "connect": {"endpoints": [router]},
            }))
            .map_err(|_| eyre!("invalid Zenoh router endpoint"));
        }
        let file = self
            .config
            .clone()
            .or_else(|| std::env::var_os("ZENOH_CONFIG").map(PathBuf::from));
        match file {
            Some(path) => zenoh::Config::from_file(path).map_err(|error| eyre!(error)),
            None => Ok(zenoh::Config::default()),
        }
    }
}

fn normalize_namespace(namespace: &str) -> String {
    let namespace = namespace.trim_matches('/');
    if namespace.is_empty() {
        "/".to_string()
    } else {
        format!("/{namespace}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn router_selects_a_standalone_client_and_conflicts_with_an_explicit_file() {
        let args =
            Arguments::try_parse_from(["robot_viewer", "--router", "tcp/127.0.0.1:8000"]).unwrap();
        let config = args.zenoh_config().unwrap();
        assert_eq!(config.get_json("mode").unwrap(), r#""client""#);
        assert_eq!(
            config.get_json("connect/endpoints").unwrap(),
            r#"["tcp/127.0.0.1:8000"]"#
        );
        let error = Arguments::try_parse_from([
            "robot_viewer",
            "--router",
            "tcp/127.0.0.1:8000",
            "--config",
            "session.json5",
        ])
        .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn robot_namespace_preserves_ros_z_graph_name_characters() {
        assert_eq!(normalize_namespace("42"), "/42");
        assert_eq!(normalize_namespace("robot-01"), "/robot-01");
        assert_eq!(normalize_namespace("robot_01"), "/robot_01");
    }

    #[test]
    fn explicit_namespace_is_normalized() {
        assert_eq!(normalize_namespace("/foo/bar-baz/"), "/foo/bar-baz");
    }

    #[test]
    fn root_namespace_is_normalized() {
        assert_eq!(normalize_namespace(""), "/");
        assert_eq!(normalize_namespace("/"), "/");
    }
}
