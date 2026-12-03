use std::{num::NonZeroUsize, sync::Arc, time::Duration};

use ros_z::{
    Message,
    attachment::Attachment,
    cache::Cache,
    context::ContextBuilder,
    entity::{EndpointEntity, EndpointKind, SchemaHash, TypeInfo},
    error::WireError,
    message::{SerdeCdrCodec, WireEncoder},
    qos::{QosDurability, QosHistory, QosProfile, QosReliability},
    schema::SchemaBuilder,
    time::{Clock, Time},
};
use ros_z_schema::{SchemaBundle, StructDef, TypeDef, TypeDefinition, TypeDefinitions, TypeName};
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Message)]
struct TestMessage {
    data: Vec<u8>,
    counter: u64,
}

fn topic_key_expr_for<T: Message>(node: &ros_z::node::Node, topic: &str) -> String {
    let qualified_topic = ros_z::topic_name::qualify_topic_name(
        topic,
        &node.node_entity().namespace,
        &node.node_entity().name,
    )
    .expect("topic should qualify");

    let entity = EndpointEntity {
        id: 0,
        node: node.node_entity().clone(),
        kind: EndpointKind::Publisher,
        topic: qualified_topic,
        type_info: T::type_info(),
        qos: Default::default(),
    };

    ros_z_protocol::format::topic_key_expr(&entity)
        .expect("topic key expression should build")
        .to_string()
}

fn mismatched_dynamic_schema() -> ros_z::dynamic::Schema {
    let actual = TypeName::new("test_msgs::ActualDynamicRoot").unwrap();
    std::sync::Arc::new(SchemaBundle {
        root: TypeDef::Named(actual.clone()),
        definitions: TypeDefinitions::from([(
            actual,
            TypeDefinition::Struct(StructDef { fields: vec![] }),
        )]),
    })
}

fn dynamic_schema(root_name: &str) -> ros_z::dynamic::Schema {
    let root = TypeName::new(root_name).unwrap();
    std::sync::Arc::new(SchemaBundle {
        root: TypeDef::Named(root.clone()),
        definitions: TypeDefinitions::from([(
            root,
            TypeDefinition::Struct(StructDef { fields: vec![] }),
        )]),
    })
}

async fn test_context() -> ros_z::Result<ros_z::context::Context> {
    ContextBuilder::isolated_for_test().build().await
}

#[tokio::test(flavor = "multi_thread")]
async fn node_builder_enables_schema_service_by_default() -> ros_z::Result<()> {
    let context = test_context().await?;
    let node = context
        .create_node("default_schema_service")
        .build()
        .await?;

    assert!(node.schema_service().is_some());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn node_builder_can_disable_schema_service_explicitly() -> ros_z::Result<()> {
    let context = test_context().await?;
    let node = context
        .create_node("no_schema_service")
        .without_schema_service()
        .build()
        .await?;

    assert!(node.schema_service().is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn node_builder_accepts_zenoh_native_identity() -> ros_z::Result<()> {
    let context = test_context().await?;
    let node = context
        .create_node("123node")
        .with_namespace("/42/robot-01")
        .build()
        .await?;

    assert_eq!(node.name(), "123node");
    assert_eq!(node.namespace(), "/42/robot-01");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn node_builder_rejects_protocol_reserved_identity_before_formatting() -> ros_z::Result<()> {
    let context = test_context().await?;

    let node_error = context
        .create_node("node%name")
        .build()
        .await
        .expect_err("invalid node name should fail during node build");
    assert!(matches!(
        node_error,
        ros_z::Error::Name {
            kind: ros_z::error::NameKind::Node,
            source: ros_z::topic_name::TopicNameError::InvalidNodeName(_),
            ..
        }
    ));

    let namespace_error = context
        .create_node("node")
        .with_namespace("/robot%ns")
        .build()
        .await
        .expect_err("invalid namespace should fail during node build");
    assert!(matches!(
        namespace_error,
        ros_z::Error::Name {
            kind: ros_z::error::NameKind::Namespace,
            source: ros_z::topic_name::TopicNameError::InvalidNamespace(_),
            ..
        }
    ));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn raw_subscriber_receives_sample_payload() -> zenoh::Result<()> {
    let context = ContextBuilder::isolated_for_test().build().await?;
    let node = context.create_node("raw_subscriber_node").build().await?;
    let publisher = node.publisher::<TestMessage>("/raw_topic").build().await?;
    let mut subscriber = node
        .subscriber::<TestMessage>("/raw_topic")
        .raw()
        .build()
        .await?;

    tokio::time::sleep(Duration::from_millis(100)).await;
    publisher
        .publish(
            node.clock().now(),
            &TestMessage {
                data: vec![4, 2],
                counter: 42,
            },
        )
        .await?;

    let sample = tokio::time::timeout(Duration::from_secs(1), subscriber.recv()).await??;
    assert!(!sample.payload().to_bytes().is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn dynamic_publisher_build_rejects_schema_root_that_differs_from_type_info() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("mismatched_dynamic_schema_root")
        .build()
        .await
        .expect("Failed to create node");
    let schema = mismatched_dynamic_schema();
    let type_info = TypeInfo::new(
        "test_msgs::AdvertisedDynamicRoot",
        ros_z_schema::compute_hash(schema.as_ref()).unwrap(),
    );

    let builder = node.dynamic_publisher("/mismatched_dynamic_schema_root", type_info, schema);
    let error = builder
        .build()
        .await
        .expect_err("mismatched schema root should fail dynamic publisher build");

    match error {
        ros_z::Error::Wire(source) => match source.as_ref() {
            ros_z::error::WireError::DynamicSchema {
                endpoint_kind,
                topic,
                source,
            } => {
                assert_eq!(*endpoint_kind, "publisher");
                assert_eq!(topic, "/mismatched_dynamic_schema_root");
                assert!(source.to_string().contains("schema root"));
                assert!(
                    source
                        .to_string()
                        .contains("test_msgs::AdvertisedDynamicRoot")
                );
                assert!(source.to_string().contains("test_msgs::ActualDynamicRoot"));
            }
            other => panic!("expected dynamic schema wire error, got {other:?}"),
        },
        other => panic!("expected wire error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn dynamic_publisher_build_rejects_schema_hash_that_differs_from_type_info() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("mismatched_dynamic_schema_hash_publisher")
        .build()
        .await
        .expect("Failed to create node");
    let schema = dynamic_schema("test_msgs::HashCheckedDynamicRoot");
    let type_info = TypeInfo::new("test_msgs::HashCheckedDynamicRoot", SchemaHash::zero());

    let builder = node.dynamic_publisher("/mismatched_dynamic_schema_hash", type_info, schema);
    let error = builder
        .build()
        .await
        .expect_err("mismatched schema hash should fail dynamic publisher build");

    match error {
        ros_z::Error::Wire(source) => match source.as_ref() {
            ros_z::error::WireError::DynamicSchema {
                endpoint_kind,
                topic,
                source,
            } => {
                assert_eq!(*endpoint_kind, "publisher");
                assert_eq!(topic, "/mismatched_dynamic_schema_hash");
                assert!(source.to_string().contains("schema hash"));
            }
            other => panic!("expected dynamic schema wire error, got {other:?}"),
        },
        other => panic!("expected wire error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn dynamic_subscriber_build_rejects_schema_hash_that_differs_from_type_info() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("mismatched_dynamic_schema_hash_subscriber")
        .build()
        .await
        .expect("Failed to create node");
    let schema = dynamic_schema("test_msgs::HashCheckedDynamicRoot");
    let type_info = TypeInfo::new("test_msgs::HashCheckedDynamicRoot", SchemaHash::zero());

    let builder = node.dynamic_subscriber("/mismatched_dynamic_schema_hash", type_info, schema);
    let error = builder
        .build()
        .await
        .expect_err("mismatched schema hash should fail dynamic subscriber build");

    match error {
        ros_z::Error::Wire(source) => match source.as_ref() {
            ros_z::error::WireError::DynamicSchema {
                endpoint_kind,
                topic,
                source,
            } => {
                assert_eq!(*endpoint_kind, "subscriber");
                assert_eq!(topic, "/mismatched_dynamic_schema_hash");
                assert!(source.to_string().contains("schema hash"));
            }
            other => panic!("expected dynamic schema wire error, got {other:?}"),
        },
        other => panic!("expected wire error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn endpoint_factories_defer_topic_errors_to_build() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("deferred_topic_errors")
        .build()
        .await
        .expect("Failed to create node");

    let publisher_error = node
        .publisher::<TestMessage>("bad%topic")
        .build()
        .await
        .expect_err("invalid publisher topic should fail during build");
    assert!(matches!(
        publisher_error,
        ros_z::Error::Name {
            kind: ros_z::error::NameKind::Topic,
            ..
        }
    ));

    let subscriber_error = node
        .subscriber::<TestMessage>("bad%topic")
        .build()
        .await
        .expect_err("invalid subscriber topic should fail during build");
    assert!(matches!(
        subscriber_error,
        ros_z::Error::Name {
            kind: ros_z::error::NameKind::Topic,
            ..
        }
    ));

    let dynamic_auto_error = node
        .dynamic_subscriber_auto("bad%topic", Duration::from_millis(1))
        .build()
        .await
        .expect_err("invalid dynamic auto-subscriber topic should fail during build");
    assert!(matches!(
        dynamic_auto_error,
        ros_z::Error::Name {
            kind: ros_z::error::NameKind::Topic,
            ..
        }
    ));

    let schema_discovery_error = node
        .discover_topic_schema("bad%topic", Duration::from_millis(1))
        .await
        .expect_err("invalid schema-discovery topic should fail before graph lookup");
    assert!(matches!(
        schema_discovery_error,
        ros_z::dynamic::DynamicError::TopicName { topic, .. } if topic == "bad%topic"
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_basic_pubsub() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("test_node")
        .build()
        .await
        .expect("Failed to create node");

    let publisher = node
        .publisher::<TestMessage>("/test_topic")
        .build()
        .await
        .unwrap();

    let subscriber = node
        .subscriber::<TestMessage>("/test_topic")
        .build()
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(100)).await;

    let message = TestMessage {
        data: vec![1, 2, 3, 4, 5],
        counter: 42,
    };
    publisher
        .publish(node.clock().now(), &message)
        .await
        .unwrap();

    let received_msg = tokio::time::timeout(Duration::from_secs(1), subscriber.recv())
        .await
        .expect("receive should not time out")
        .expect("receive should succeed");
    assert_eq!(received_msg, message);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transient_local_build_waits_for_initial_replay() -> ros_z::Result<()> {
    let context = ContextBuilder::isolated_for_test().build().await?;
    let pub_node = context
        .create_node("transient_build_order_pub")
        .build()
        .await?;
    let sub_node = context
        .create_node("transient_build_order_sub")
        .build()
        .await?;
    let topic = "/transient_local_build_waits_for_initial_replay";
    let qos = QosProfile {
        durability: QosDurability::TransientLocal,
        reliability: QosReliability::Reliable,
        history: QosHistory::KeepLast(NonZeroUsize::new(1).unwrap()),
        ..Default::default()
    };

    let publisher = pub_node
        .publisher::<TestMessage>(topic)
        .qos(qos)
        .build()
        .await?;
    let message = TestMessage {
        data: vec![1, 3, 5],
        counter: 13,
    };
    publisher.publish(pub_node.clock().now(), &message).await?;

    let subscriber = sub_node
        .subscriber::<TestMessage>(topic)
        .qos(qos)
        .build()
        .await?;
    let received = tokio::select! {
        biased;
        result = subscriber.recv() => result?,
        () = std::future::ready(()) => {
            panic!("initial replay should be queued before build returns")
        }
    };

    assert_eq!(received, message);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_multiple_messages() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("multi_msg_node")
        .build()
        .await
        .expect("Failed to create node");

    let publisher = node
        .publisher::<TestMessage>("/multi_topic")
        .build()
        .await
        .unwrap();

    let subscriber = node
        .subscriber::<TestMessage>("/multi_topic")
        .build()
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(100)).await;

    for i in 0..5 {
        let message = TestMessage {
            data: vec![i as u8; 100],
            counter: i,
        };
        publisher
            .publish(node.clock().now(), &message)
            .await
            .unwrap();
    }

    for i in 0..5 {
        let received_msg = tokio::time::timeout(Duration::from_secs(1), subscriber.recv())
            .await
            .expect("receive should not time out")
            .expect("receive should succeed");
        assert_eq!(received_msg.counter, i);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn dynamic_publisher_advertises_explicit_schema_hash() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("dynamic_explicit_schema_hash")
        .build()
        .await
        .expect("Failed to create node");
    let topic = "/dynamic_explicit_schema_hash";
    let root_name = "test_msgs::DynamicExplicitHash".to_string();
    let root_type_name = TypeName::new(&root_name).unwrap();
    let mut builder = SchemaBuilder::new();
    let root = builder
        .define_struct(root_type_name, |fields| {
            fields.field::<String>("data")?;
            Ok(())
        })
        .unwrap();
    let root_schema = std::sync::Arc::new(builder.finish(root).unwrap());
    let schema_hash = ros_z_schema::compute_hash(root_schema.as_ref()).unwrap();

    let _publisher = node
        .dynamic_publisher(topic, TypeInfo::new(&root_name, schema_hash), root_schema)
        .build()
        .await
        .expect("publisher should build");

    tokio::time::sleep(Duration::from_millis(100)).await;

    let graph_data = node.graph().lock();
    let endpoint = graph_data
        .publishers_on(topic)
        .find(|endpoint| endpoint.topic == topic)
        .expect("dynamic publisher should be discoverable");
    let advertised = endpoint.type_info.clone();
    let registered = node
        .schema_service()
        .expect("schema service")
        .get_schema(&root_name, &schema_hash)
        .expect("schema lookup should succeed")
        .expect("schema should be registered under root hash");

    assert_eq!(advertised.name, root_name);
    assert_eq!(advertised.hash, schema_hash);
    assert_eq!(registered.schema_hash, schema_hash);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn recv_with_metadata_includes_transport_and_source_timestamps() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("metadata_node")
        .build()
        .await
        .expect("Failed to create node");

    let publisher = node
        .publisher::<TestMessage>("/metadata_topic")
        .build()
        .await
        .unwrap();

    let subscriber = node
        .subscriber::<TestMessage>("/metadata_topic")
        .build()
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(100)).await;

    let message = TestMessage {
        data: vec![9, 8, 7],
        counter: 7,
    };
    publisher
        .publish(node.clock().now(), &message)
        .await
        .unwrap();

    let received = tokio::time::timeout(Duration::from_secs(1), subscriber.recv_with_metadata())
        .await
        .expect("receive should not time out")
        .expect("receive should succeed");
    assert_eq!(received.message, message);
    assert!(received.transport_time.is_some());
    assert_eq!(received.sequence_number, 0);
    assert_ne!(received.source_global_id, ros_z::EndpointGlobalId::ZERO);
    assert_eq!(
        received.publication_id().sequence_number(),
        received.sequence_number
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_publish_preserves_explicit_source_time() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("explicit_source_time_node")
        .build()
        .await
        .expect("Failed to create node");

    let publisher = node
        .publisher::<TestMessage>("/explicit_source_time_topic")
        .build()
        .await
        .unwrap();

    let subscriber = node
        .subscriber::<TestMessage>("/explicit_source_time_topic")
        .build()
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(100)).await;

    let message = TestMessage {
        data: vec![4, 5, 6],
        counter: 42,
    };
    let source_time = Time::from_nanos(123_456_789);

    publisher.publish(source_time, &message).await.unwrap();

    let received = tokio::time::timeout(Duration::from_secs(1), subscriber.recv_with_metadata())
        .await
        .expect("receive should not time out")
        .expect("receive should succeed");

    assert_eq!(received.message, message);
    assert_eq!(received.source_time, source_time);
    assert_eq!(received.sequence_number, 0);
    assert_ne!(received.source_global_id, ros_z::EndpointGlobalId::ZERO);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_publish_keeps_its_source_time_and_id_until_polled() {
    let clock = Clock::logical(Time::zero());
    let context = ContextBuilder::isolated_for_test()
        .with_clock(clock.clone())
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("prepared_explicit_source_time_node")
        .build()
        .await
        .expect("Failed to create node");

    let publisher = node
        .publisher::<TestMessage>("/prepared_explicit_source_time_topic")
        .build()
        .await
        .unwrap();

    let subscriber = node
        .subscriber::<TestMessage>("/prepared_explicit_source_time_topic")
        .build()
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(100)).await;

    let first_message = TestMessage {
        data: vec![6, 5, 4],
        counter: 43,
    };
    let first_time = Time::from_nanos(987_654_321);
    let first = publisher.prepare(first_time);
    let first_id = first.id();

    clock.advance(Duration::from_secs(5)).unwrap();
    let publish_first = first.publish(&first_message);

    let second_message = TestMessage {
        data: vec![3, 2, 1],
        counter: 44,
    };
    let second_time = Time::from_nanos(123_456_789);
    let second = publisher.prepare(second_time);
    let second_id = second.id();
    assert_ne!(first_id, second_id);

    clock.advance(Duration::from_secs(5)).unwrap();
    second.publish(&second_message).await.unwrap();
    publish_first.await.unwrap();

    for (message, source_time, reserved_id) in [
        (second_message, second_time, second_id),
        (first_message, first_time, first_id),
    ] {
        let received =
            tokio::time::timeout(Duration::from_secs(1), subscriber.recv_with_metadata())
                .await
                .expect("receive should not time out")
                .expect("receive should succeed");
        assert_eq!(received.message, message);
        assert_eq!(received.source_time, source_time);
        assert_eq!(received.publication_id(), reserved_id);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_subscriber_errors_when_sample_has_no_attachment() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("missing_attachment_subscriber")
        .build()
        .await
        .expect("Failed to create node");

    let topic = "/missing_attachment_pubsub";
    let subscriber = node
        .subscriber::<TestMessage>(topic)
        .build()
        .await
        .expect("Failed to create subscriber");
    let key_expr = topic_key_expr_for::<TestMessage>(&node, topic);
    let message = TestMessage {
        data: vec![1, 2, 3],
        counter: 99,
    };

    tokio::time::sleep(Duration::from_millis(100)).await;
    node.session()
        .put(
            key_expr,
            SerdeCdrCodec::<TestMessage>::serialize(&message).unwrap(),
        )
        .await
        .expect("raw put should succeed");

    let error = tokio::time::timeout(Duration::from_secs(1), subscriber.recv_with_metadata())
        .await
        .expect("receive should not time out")
        .expect_err("typed receive should reject samples without attachments");

    match error {
        ros_z::Error::Wire(source) => match source.as_ref() {
            ros_z::error::WireError::MissingSampleAttachment => {}
            other => panic!("expected missing sample attachment, got {other:?}"),
        },
        other => panic!("expected wire error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_large_payload() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");
    let node = context
        .create_node("large_payload_node")
        .build()
        .await
        .expect("Failed to create node");

    let publisher = node
        .publisher::<TestMessage>("/large_topic")
        .build()
        .await
        .unwrap();

    let subscriber = node
        .subscriber::<TestMessage>("/large_topic")
        .build()
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(100)).await;

    let message = TestMessage {
        data: vec![0xAB; 1024 * 1024],
        counter: 999,
    };
    publisher
        .publish(node.clock().now(), &message)
        .await
        .unwrap();

    let received_msg = tokio::time::timeout(Duration::from_secs(2), subscriber.recv())
        .await
        .expect("receive should not time out")
        .expect("receive should succeed");
    assert_eq!(received_msg.counter, 999);
    assert_eq!(received_msg.data.len(), 1024 * 1024);
    assert_eq!(received_msg.data[0], 0xAB);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_vec_u8_pubsub() {
    let context = ContextBuilder::isolated_for_test()
        .build()
        .await
        .expect("Failed to create context");

    let publisher_handle = tokio::spawn({
        let context = context.clone();
        async move {
            let node = context
                .create_node("test_publisher")
                .build()
                .await
                .expect("Failed to create node");

            let publisher = node
                .publisher::<Vec<u8>>("zbuf_topic")
                .build()
                .await
                .expect("Failed to create publisher");

            let mut buffer = vec![0xAA; 16];
            buffer[0..8].copy_from_slice(&42u64.to_le_bytes());

            let message = buffer;

            // Give the subscriber time to declare before publishing
            tokio::time::sleep(Duration::from_millis(500)).await;
            publisher
                .publish(node.clock().now(), &message)
                .await
                .expect("Failed to publish");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });

    let subscriber_handle = tokio::spawn({
        let context = context.clone();
        async move {
            let node = context
                .create_node("test_subscriber")
                .build()
                .await
                .expect("Failed to create node");

            let subscriber = node
                .subscriber::<Vec<u8>>("zbuf_topic")
                .build()
                .await
                .expect("Failed to create subscriber");

            let received_msg = tokio::time::timeout(Duration::from_secs(2), subscriber.recv())
                .await
                .expect("receive should not time out")
                .expect("receive should succeed");

            assert_eq!(received_msg.len(), 16);
            let timestamp_bytes = &received_msg[0..8];
            let timestamp = u64::from_le_bytes(timestamp_bytes.try_into().unwrap());
            assert_eq!(timestamp, 42);
        }
    });

    publisher_handle.await.expect("Publisher task panicked");
    subscriber_handle.await.expect("Subscriber task panicked");
}

async fn wait_for_cached_message<T>(cache: &Cache<T>) -> (Time, Arc<T>) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(entry) = cache.get_latest_with_stamp() {
                return entry;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("cache should receive a valid sample")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_source_time_indexes_cache_with_and_without_transport_time() -> ros_z::Result<()> {
    for enabled in [true, false] {
        // Isolated contexts already use native Zenoh config. Override its timestamping default.
        let context = ContextBuilder::isolated_for_test()
            .with_json("timestamping/enabled", enabled)
            .build()
            .await?;
        let node = context.create_node("explicit_source_time").build().await?;
        let topic = "/explicit_source_time_topic";
        let publisher = node.publisher::<TestMessage>(topic).build().await?;
        let subscriber = node.subscriber::<TestMessage>(topic).build().await?;
        let cache = node
            .subscriber::<TestMessage>(topic)
            .cache(1)
            .build()
            .await?;

        let message = TestMessage {
            data: vec![4, 5, 6],
            counter: 42,
        };
        let source_time = Time::from_nanos(123_456_789);
        publisher.publish(source_time, &message).await?;

        let received =
            tokio::time::timeout(Duration::from_secs(2), subscriber.recv_with_metadata())
                .await
                .expect("receive should not time out")?;
        assert_eq!(received.message, message);
        assert_eq!(received.source_time, source_time);
        assert_eq!(received.transport_time.is_some(), enabled);
        assert_ne!(received.transport_time, Some(source_time));

        let (stamp, cached) = wait_for_cached_message(&cache).await;
        assert_eq!(stamp, source_time);
        assert_eq!(*cached, message);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_receive_rejects_invalid_samples_and_caches_continue() -> ros_z::Result<()> {
    let context = test_context().await?;
    let node = context.create_node("invalid_samples").build().await?;
    let topic = "/invalid_samples";
    let subscriber = node.subscriber::<TestMessage>(topic).build().await?;
    let publisher = node.publisher::<TestMessage>(topic).build().await?;
    let source_cache = node
        .subscriber::<TestMessage>(topic)
        .cache(8)
        .build()
        .await?;
    let extractor_cache = node
        .subscriber::<TestMessage>(topic)
        .cache(8)
        .with_stamp(|message| Time::from_nanos(message.counter as i64))
        .build()
        .await?;

    let key_expr = topic_key_expr_for::<TestMessage>(&node, topic);
    let payload = SerdeCdrCodec::<TestMessage>::serialize(&TestMessage {
        data: vec![1, 2, 3],
        counter: 99,
    })
    .unwrap();
    let attachment = zenoh::bytes::ZBytes::from(Attachment::with_source_time(
        0,
        ros_z::EndpointGlobalId::from([1; ros_z::ENDPOINT_GLOBAL_ID_SIZE]),
        Time::from_nanos(88),
    ));
    let session = node.session();
    session.put(&key_expr, payload.clone()).await.unwrap();
    session
        .put(&key_expr, payload)
        .attachment(vec![0_u8])
        .await
        .unwrap();
    session
        .put(&key_expr, Vec::<u8>::new())
        .attachment(attachment)
        .await
        .unwrap();

    let message = TestMessage {
        data: vec![4, 5, 6],
        counter: 42,
    };
    let source_time = Time::from_nanos(77);
    publisher.publish(source_time, &message).await?;

    let mut errors = Vec::new();
    for _ in 0..3 {
        let error = tokio::time::timeout(Duration::from_secs(2), subscriber.recv_with_metadata())
            .await
            .expect("receive should not time out")
            .expect_err("typed receive should reject invalid samples");
        let ros_z::Error::Wire(error) = error else {
            panic!("expected wire error, got {error:?}");
        };
        errors.push(*error);
    }
    assert!(
        matches!(
            errors.as_slice(),
            [
                WireError::MissingSampleAttachment,
                WireError::SampleAttachmentDecode { .. },
                WireError::Decode { .. },
            ]
        ),
        "unexpected wire errors: {errors:?}"
    );

    for (cache, expected_stamp) in [
        (&source_cache, source_time),
        (&extractor_cache, Time::from_nanos(message.counter as i64)),
    ] {
        let (stamp, cached) = wait_for_cached_message(cache).await;
        assert_eq!(stamp, expected_stamp);
        assert_eq!(*cached, message);
        assert_eq!(cache.len(), 1);
    }
    Ok(())
}
