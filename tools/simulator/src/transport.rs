use color_eyre::{Result, eyre::eyre};
use ros_z::config::isolated_config;
use zenoh::Config;

/// Connect only to the specified router, without scouting or opening a listener.
pub fn isolated_client_config(router: &str) -> zenoh::Result<Config> {
    let mut config = isolated_config();
    config.insert_json5("mode", "'client'")?;
    config.insert_json5("listen/endpoints", "[]")?;
    config.insert_json5(
        "connect/endpoints",
        &serde_json::json!([router]).to_string(),
    )?;
    Ok(config)
}

/// A router that accepts connections on an ephemeral loopback port only.
pub fn loopback_router_config() -> Config {
    let mut config = isolated_config();
    config
        .insert_json5("mode", "'router'")
        .expect("valid router mode");
    config
}

pub(crate) async fn booster_session() -> Result<zenoh::Session> {
    let mut config = isolated_config();
    config
        .insert_json5("listen/endpoints", "[]")
        .map_err(|error| eyre!("{error}"))?;
    zenoh::open(config).await.map_err(|error| eyre!("{error}"))
}

pub async fn router(port: u16) -> Result<zenoh::Session> {
    let mut config = loopback_router_config();
    config
        .insert_json5("listen/endpoints", &format!("['tcp/127.0.0.1:{port}']"))
        .map_err(|error| eyre!("{error}"))?;
    zenoh::open(config)
        .await
        .map_err(|error| eyre!("Opening simulator router on loopback port {port}: {error}"))
}
