use zenoh::Config;

/// A peer bound to an ephemeral loopback port with no configured connections or discovery.
/// Use this as a starting point for tests that need specific Zenoh settings.
pub fn isolated_config() -> Config {
    Config::from_json5(
        "{
            mode: 'peer',
            connect: { endpoints: [] },
            listen: { endpoints: ['tcp/127.0.0.1:0'] },
            scouting: { multicast: { enabled: false }, gossip: { enabled: false } },
        }",
    )
    .expect("valid static loopback config")
}
