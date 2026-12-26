use super::*;
use ros_z::message::{SerdeCdrCodec, WireDecoder};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recording_drains_on_shutdown_and_disabled_recording_does_not_subscribe() {
    for enabled in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        std::fs::write(
            path.join("simulator_recording.json5"),
            format!("{{mcap_enabled:{enabled}}}"),
        )
        .unwrap();
        let layers = vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("parameters"),
            path.to_owned(),
        ];
        let mut context = ContextBuilder::isolated_for_test()
            .with_namespace("/robot")
            .with_parameter_layers(layers.clone())
            .build()
            .await
            .unwrap();
        let runtime = Arc::new(RobotRuntime::new().unwrap());
        let telemetry = Telemetry::start(path.to_owned(), &mut context, "/robot", &layers, runtime)
            .await
            .unwrap();
        let producer = context.create_node("producer").build().await.unwrap();
        let publisher = producer.publisher::<u32>("sample").build().await.unwrap();
        assert_eq!(telemetry.mcap_enabled(), enabled);
        for value in 0..20 {
            publisher
                .publish(context.clock().now(), &value)
                .await
                .unwrap();
        }
        drop((publisher, producer));
        assert_eq!(telemetry.finish(None).await, None);
        let file = path.join("recording.mcap");
        assert_eq!(file.exists(), enabled);
        if enabled {
            let bytes = std::fs::read(file).unwrap();
            let values: Vec<_> = mcap::MessageStream::new(&bytes)
                .unwrap()
                .map(|message| SerdeCdrCodec::<u32>::deserialize(&message.unwrap().data).unwrap())
                .collect();
            assert_eq!(values, (0..20).collect::<Vec<_>>());
        }
        context.shutdown().unwrap();
    }
}

fn read_json(path: PathBuf) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_startup_preserves_a_previous_attempt_that_finishes_later() -> Result<()> {
    use crate::{
        RobotId,
        network::Ports,
        robotics::{HulkDriver, ObservationWorkers, RobotSettings},
    };

    let session = tempfile::tempdir()?;
    let namespace = crate::robot_namespace(RobotId::FIRST);
    let first = robot_directory(session.path(), &namespace)?;
    assert_eq!(first, session.path().join("hulks/1"));
    std::fs::write(
        session.path().join("simulator_recording.json5"),
        "{mcap_enabled:true}",
    )?;
    let layers = [
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("parameters"),
        session.path().to_owned(),
    ];
    let mut context = ContextBuilder::isolated_for_test()
        .with_namespace(&namespace)
        .with_parameter_layers(layers.clone())
        .build()
        .await?;
    let telemetry = Telemetry::start(
        first.clone(),
        &mut context,
        &namespace,
        &layers,
        Arc::new(RobotRuntime::new()?),
    )
    .await?;

    let retry = robot_directory(session.path(), &namespace)?;
    let mut configuration =
        crate::setup::Settings::default().configuration(&crate::Paths::test(), None)?;
    configuration.mcap_enabled = Some(true);
    // Trigger validation after the recorder is running, before loading any models.
    configuration.field.goal_height += 1.0;
    let settings = RobotSettings {
        workers: Arc::new(ObservationWorkers::new(1)?),
        recording_directory: retry.clone(),
        player: hsl_network_messages::PlayerNumber::One,
        id: RobotId::FIRST,
        clock: Clock::logical(Clock::wallclock().now()),
        ports: Ports {
            state: 0,
            returns: 0,
            team: 0,
            team_relay: 0,
        },
    };
    let error = HulkDriver::start(
        configuration,
        settings,
        Default::default(),
        &Default::default(),
    )
    .await
    .err()
    .unwrap();
    assert!(
        error.to_string().contains("Goal height is shared"),
        "{error:#}"
    );
    assert_eq!(telemetry.finish(None).await, None);
    context.shutdown()?;

    assert!(read_json(first.join("finished.json"))["error"].is_null());
    let status = read_json(retry.join("finished.json"));
    assert_eq!(status["error"], format!("Robot startup failed: {error:#}"));
    assert_eq!(read_json(retry.join("robot.json"))["namespace"], namespace);
    for path in [first, retry] {
        let bytes = std::fs::read(path.join("recording.mcap"))?;
        assert!(mcap::Summary::read(&bytes)?.is_some());
    }
    Ok(())
}

#[test]
#[ignore = "requires motion models and ONNX Runtime"]
fn retry_failed_player_addition_with_recording_enabled() -> Result<()> {
    use crate::{TeamId, setup::Settings, team::Team};

    let models = tempfile::tempdir()?;
    let mut configuration = Settings::default().configuration(&crate::Paths::test(), None)?;
    for entry in std::fs::read_dir(&configuration.paths.model_directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("K1_") {
            std::fs::copy(entry.path(), models.path().join(entry.file_name()))?;
        }
    }
    configuration.paths.model_directory = models.path().to_owned();
    configuration.mcap_enabled = Some(true);
    let pose = crate::team::spawn_pose(&configuration.field.dimensions, 1);
    let runtime = tokio::runtime::Runtime::new()?;
    let team = Team::new(&runtime, configuration, Default::default())?;
    let walk = models.path().join("K1_walk.onnx");
    let hidden = models.path().join("hidden");
    std::fs::rename(&walk, &hidden)?;
    let error = runtime.block_on(team.add(TeamId::Hulks, pose)).unwrap_err();
    assert!(error.to_string().contains("motion_inference"), "{error:#}");
    std::fs::rename(hidden, walk)?;
    let id = runtime.block_on(team.add(TeamId::Hulks, pose))?;
    assert_eq!(id.number, 2);
    let directory = team.recording_directory().join("hulks");
    drop(team);
    assert!(finish_recordings().is_empty());
    for (path, expected_error) in [
        (
            directory.join("2"),
            Some(format!("Robot startup failed: {error:#}")),
        ),
        (directory.join("2-attempt-2"), None),
    ] {
        assert_eq!(read_json(path.join("robot.json"))["namespace"], "/hulks/2");
        let status = read_json(path.join("finished.json"));
        assert_eq!(status["mcap_enabled"], true);
        assert_eq!(status["error"], serde_json::json!(expected_error));
        let bytes = std::fs::read(path.join("recording.mcap"))?;
        let summary = mcap::Summary::read(&bytes)?.unwrap();
        assert!(summary.stats.unwrap().message_count > 0);
    }
    Ok(())
}
