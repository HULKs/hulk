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
