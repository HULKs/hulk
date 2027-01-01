use super::*;
use hsl_network_messages::{HulkMessage, PlayerNumber, StateMessage};
use std::{net::UdpSocket as StdSocket, time::Duration};
use tokio::net::UdpSocket;
use types::{filtered_game_state::FilteredGameState, players::Players, world_state::PlayerState};

fn drive_clock(context: &Context) -> tokio::task::JoinHandle<()> {
    let clock = context.clock().clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            clock.advance(Duration::from_millis(10)).unwrap();
        }
    })
}

fn reserve_port() -> StdSocket {
    StdSocket::bind("127.0.0.1:0").unwrap()
}

// Protocol v20 from crates/hsl_network_messages/headers/RoboCupGameControlData.hpp.
fn game_packet(state: u8, penalized: bool) -> Vec<u8> {
    let mut bytes = vec![0; 158];
    bytes[..4].copy_from_slice(b"RGme");
    bytes[4] = 20;
    bytes[6] = 5;
    bytes[10] = state;
    bytes[12] = 1;
    bytes[13] = 24;
    bytes[14..16].copy_from_slice(&600i16.to_le_bytes());
    for (offset, team) in [(18, 24), (88, 25)] {
        bytes[offset] = team;
        bytes[offset + 3] = 1;
        bytes[offset + 8..offset + 10].copy_from_slice(&1000u16.to_le_bytes());
    }
    if penalized {
        bytes[18 + 10 + 2 * 3] = 6;
    } // HULKs player three, PickUp.
    bytes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_udp_game_controller_returns_penalties_and_team_messages() {
    let gc_port = reserve_port();
    let hsl_port = reserve_port();
    let gc_address = gc_port.local_addr().unwrap();
    let hsl_address = hsl_port.local_addr().unwrap();
    let returns = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let parameters = tempfile::tempdir().unwrap();
    std::fs::write(parameters.path().join("message_receiver.json5"), serde_json::json!({"ports": {
        "game_controller_state": gc_address.port(), "game_controller_return": returns.local_addr().unwrap().port(),
        "hsl": hsl_address.port(), "hsl_broadcast_address": {"octets": [127,0,0,1]}
    }}).to_string()).unwrap();
    // A private peer prevents this test from discovering another running robot.
    let context = Arc::new(
        ContextBuilder::isolated_for_test()
            .with_clock(ros_z::time::Clock::logical(
                ros_z::time::Clock::wallclock().now(),
            ))
            .with_namespace("/network_test")
            .with_parameter_layers([
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../etc/parameters/base"),
                parameters.path().to_owned(),
            ])
            .build()
            .await
            .unwrap(),
    );
    let clock_driver = drive_clock(&context);
    let node = context.create_node("observer").build().await.unwrap();
    let raw_game = node
        .subscriber::<Option<types::game_controller_state::GameControllerState>>(
            "game_controller_state",
        )
        .cache(1)
        .build()
        .await
        .unwrap();
    let game = node
        .subscriber::<FilteredGameControllerState>("filtered_game_controller_state")
        .build()
        .await
        .unwrap();
    let players = node
        .subscriber::<Players<Option<TimeWrapper<PlayerState>>>>("player_states")
        .build()
        .await
        .unwrap();
    let mut tasks = JoinSet::new();
    tasks.spawn(global_parameter_provider::run_boxed(context.clone()));
    tasks.spawn(behavior_node::run_boxed(context.clone()));
    let (_control, sdk) = crate::simulated_sdk::subscribe(context.session())
        .await
        .unwrap();
    tasks.spawn(sdk);
    let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    drop(gc_port);
    drop(hsl_port);
    spawn_network(&context, &mut tasks);
    tokio::time::timeout(Duration::from_secs(8), async {
        // Repetition models the real GC and allows subscriptions to finish discovery.
        loop {
            sender
                .send_to(&game_packet(1, false), gc_address)
                .await
                .unwrap();
            if let Ok(Ok(state)) =
                tokio::time::timeout(Duration::from_millis(50), game.recv()).await
            {
                assert_eq!(state.game_state, FilteredGameState::Ready);
                break;
            }
            assert!(tasks.try_join_next().is_none(), "a network node exited");
        }
        let mut buffer = [0; 1024];
        // Keep the controller alive while the robot initializes its return path.
        let length = loop {
            sender
                .send_to(&game_packet(1, false), gc_address)
                .await
                .unwrap();
            if let Ok(result) =
                tokio::time::timeout(Duration::from_millis(100), returns.recv(&mut buffer)).await
            {
                break result.unwrap();
            }
        };
        assert_eq!(&buffer[..4], b"RGrt");
        assert_eq!(length, 32);
        assert_eq!(buffer[5], 3);
        assert_eq!(buffer[6], 24);
        loop {
            sender
                .send_to(&game_packet(1, true), gc_address)
                .await
                .unwrap();
            let state = game.recv().await.unwrap();
            if state.penalties[PlayerNumber::Three].is_some() {
                break;
            }
        }
        let teammate = bincode::serialize(&HulkMessage::State(StateMessage {
            player_number: PlayerNumber::Two,
            pose: linear_algebra::Pose2::zero(),
            ball_position: None,
            head_yaw: 0.0,
        }))
        .unwrap();
        loop {
            sender.send_to(&teammate, hsl_address).await.unwrap();
            if let Ok(Ok(state)) =
                tokio::time::timeout(Duration::from_millis(50), players.recv()).await
                && state[PlayerNumber::Two].is_some()
            {
                break;
            }
        }
    })
    .await
    .expect("real network pipeline should receive UDP and send a GC return packet");
    clock_driver.abort();
    let _ = clock_driver.await;
    let frozen = context.clock().now();
    // Real UDP reception continues while the robotics clock is stopped.
    // Match time belongs to the external controller, not the local clock.
    for remaining in [599i16, 598] {
        let mut packet = game_packet(3, false);
        packet[14..16].copy_from_slice(&remaining.to_le_bytes());
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                sender.send_to(&packet, gc_address).await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                if raw_game.get_latest().is_some_and(|value| {
                    value.as_ref().as_ref().is_some_and(|game| {
                        game.remaining_time_in_half == Duration::from_secs(remaining as u64)
                    })
                }) {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(context.clock().now(), frozen);
        assert_eq!(raw_game.latest_stamp(), Some(frozen));
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    context.shutdown().unwrap();
    // The message handler must release both UDP ports when the simulator closes.
    StdSocket::bind(gc_address).unwrap();
    StdSocket::bind(hsl_address).unwrap();
}

// Run through tests/hsl/roundtrip.sh: requires the real upstream runtime in another
// network namespace shared by both applications.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires upstream HSL GameController; run tools/simulator/tests/hsl/roundtrip.sh"]
async fn upstream_hsl_game_controller_roundtrip() {
    let exchange = PathBuf::from(std::env::var("HSL_EXCHANGE").expect("roundtrip runner"));
    let parameters = tempfile::tempdir().unwrap();
    std::fs::write(
        parameters.path().join("message_receiver.json5"),
        r#"{ports: {hsl_broadcast_address: {octets: [10,0,255,255]}}}"#,
    )
    .unwrap();
    let context = Arc::new(
        ContextBuilder::isolated_for_test()
            .with_clock(ros_z::time::Clock::logical(
                ros_z::time::Clock::wallclock().now(),
            ))
            .with_namespace("/hsl_roundtrip")
            .with_parameter_layers([
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../etc/parameters/base"),
                parameters.path().to_owned(),
            ])
            .build()
            .await
            .unwrap(),
    );
    let clock_driver = drive_clock(&context);
    let node = context.create_node("observer").build().await.unwrap();
    let game = node
        .subscriber::<FilteredGameControllerState>("filtered_game_controller_state")
        .build()
        .await
        .unwrap();
    let mut tasks = JoinSet::new();
    tasks.spawn(global_parameter_provider::run_boxed(context.clone()));
    tasks.spawn(behavior_node::run_boxed(context.clone()));
    let (_control, sdk) = crate::simulated_sdk::subscribe(context.session())
        .await
        .unwrap();
    tasks.spawn(sdk);
    spawn_network(&context, &mut tasks);
    tasks.spawn(whistle_filter::run_boxed(context.clone()));
    let (pulse, receiver) = tokio::sync::watch::channel(None);
    let whistle_context = context.clone();
    tasks.spawn(async move { crate::whistle::run(&whistle_context, receiver).await });
    let raw_game = node
        .subscriber::<Option<types::game_controller_state::GameControllerState>>(
            "game_controller_state",
        )
        .cache(1)
        .build()
        .await
        .unwrap();
    let team_messages = node
        .publisher::<types::messages::OutgoingMessage>("outputs/message")
        .build()
        .await
        .unwrap();
    let latest = || {
        raw_game
            .get_latest()
            .and_then(|sample| sample.as_ref().clone())
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        for (stage, penalized) in [
            ("ready", false),
            ("penalized", true),
            ("unpenalized", false),
        ] {
            loop {
                tokio::select! {
                    state = game.recv() => {
                        let state = state.unwrap();
                        if state.game_state == FilteredGameState::Ready
                            && state.penalties[PlayerNumber::Three].is_some() == penalized
                        {
                            std::fs::write(exchange.join(stage), b"observed").unwrap();
                            eprintln!("Observed upstream {stage}");
                            break;
                        }
                    }
                    failure = tasks.join_next() => panic!("network node exited: {failure:?}"),
                }
            }
        }
        use hsl_network_messages::GameState;
        while game.recv().await.unwrap().game_state != FilteredGameState::Set {}
        eprintln!("Received upstream Set; injecting whistle");
        pulse.send_replace(Some(context.clock().now() + crate::whistle::PULSE_DURATION));
        while !matches!(
            game.recv().await.unwrap().game_state,
            FilteredGameState::Playing { .. }
        ) {}
        assert_eq!(latest().unwrap().game_state, GameState::Set);
        std::fs::write(exchange.join("whistle_in_set"), b"observed").unwrap();
        // The upstream driver now calls Playing and keeps its match clock running.
        while !latest().is_some_and(|game| game.game_state == GameState::Playing) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // A network-only fixture has no physical sensors to trigger regular
        // teammate updates. Exercise the real encoder and socket explicitly.
        let budget = || latest().unwrap().hulks_team.remaining_amount_of_messages;
        let before = budget();
        let message = types::messages::OutgoingMessage::Hsl(HulkMessage::State(StateMessage {
            player_number: PlayerNumber::Three,
            pose: linear_algebra::Pose2::zero(),
            ball_position: None,
            head_yaw: 0.0,
        }));
        while budget() == before {
            team_messages
                .publish(context.clock().now(), &message)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(budget() < before);
        clock_driver.abort();
        let _ = clock_driver.await;
        let frozen = context.clock().now();
        let remaining = latest().unwrap().remaining_time_in_half;
        while !latest().is_some_and(|game| {
            remaining.saturating_sub(game.remaining_time_in_half) >= Duration::from_secs(2)
        }) {
            assert_eq!(context.clock().now(), frozen);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(context.clock().now(), frozen);
        assert_eq!(raw_game.latest_stamp(), Some(frozen));
        eprintln!("Upstream match clock advanced two seconds with robotics time frozen");
        std::fs::write(exchange.join("paused_clock"), b"observed").unwrap();
        while !exchange.join("returns_paused").exists() {
            assert_eq!(context.clock().now(), frozen);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let resumed_driver = drive_clock(&context);
        // Wait for the upstream runtime to acknowledge new return messages after resume.
        while !exchange.join("returns_resumed").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        resumed_driver.abort();
        let _ = resumed_driver.await;
    })
    .await
    .expect("upstream GameController roundtrip");
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    context.shutdown().unwrap();
}
