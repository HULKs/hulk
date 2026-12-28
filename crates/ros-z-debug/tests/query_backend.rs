use std::{sync::Arc, time::Duration};

use ros_z::{
    Message,
    context::ContextBuilder,
    dynamic::{GetSchema, GetSchemaResponse},
    entity::{EndpointEntity, EndpointKind, Entity, NodeEntity},
    node::Node,
    pubsub::Publisher,
    service::ServiceRequest,
    time::Time,
};
use ros_z_debug::query::{
    plan::{self, Sample, Source, State, TopicSource, Value},
    *,
};
use tokio::sync::watch;

async fn test_node(name: &str, serve_schema: bool) -> Arc<Node> {
    let context = ContextBuilder::isolated_for_test().build().await.unwrap();
    let builder = context.create_node(name);
    let builder = if serve_schema {
        builder
    } else {
        builder.without_schema_service()
    };
    Arc::new(builder.build().await.unwrap())
}

#[derive(Debug, serde::Serialize, serde::Deserialize, ros_z::Message)]
struct Stamped {
    time: Time,
    value: u32,
}

async fn publish_stamped(publisher: &Publisher<Stamped>, stamp: i64, source: i64, value: u32) {
    publisher
        .publish(
            Time::from_nanos(source),
            &Stamped {
                time: Time::from_nanos(stamp),
                value,
            },
        )
        .await
        .unwrap();
}

fn reply_schema<T: Message>(request: ServiceRequest<GetSchema>) {
    request
        .reply(&GetSchemaResponse {
            successful: true,
            failure_reason: String::new(),
            schema_hash: T::schema_hash().to_hash_string(),
            schema: T::schema(),
        })
        .unwrap();
}

async fn publish_until_selected<T: Message + PartialEq>(
    node: &Node,
    publisher: &Publisher<T>,
    value: &T,
    observation: &PlanObservation,
) -> Sample {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            publisher.publish(node.clock().now(), value).await.unwrap();
            if let State::Ready(Value::Frames(frames)) = &observation.snapshot().evaluation.state
                && let Some(sample) = frames.first().map(|frame| &frame.primary)
                && decode_record::<T>(&sample.record, &sample.topic)
                    .unwrap()
                    .value
                    == *value
            {
                return sample.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[test]
fn external_backends_can_construct_observations() {
    struct Memory;

    impl Backend for Memory {
        fn topics(&self) -> TopicList {
            TopicList::new(watch::channel(Arc::new(TopicSnapshot::default())).1)
        }

        fn observe(
            &self,
            cursor: CursorHandle,
            plan: plan::QueryPlan,
        ) -> ros_z_debug::Result<PlanObservation> {
            let position = cursor.position();
            let Cursor::At(time) = position.cursor else {
                panic!("fixed cursor")
            };
            let snapshot = Arc::new(PlanSnapshot {
                revision: position.revision,
                evaluation: Arc::new(plan.evaluate(
                    time,
                    &[plan::SourceState::Absent],
                    |_, _| panic!("unexpected payload read"),
                )?),
            });
            Ok(PlanObservation::new(
                cursor,
                move || snapshot.clone(),
                watch::channel(0).1,
            ))
        }
    }
    let cursor = CursorHandle::new(Cursor::At(Time::zero()));
    let backend = Arc::new(Memory);
    assert!(!backend.topics().snapshot().loading);
    let query = plan::frame(
        vec![topic::<u64>("/missing").source()],
        vec![],
        Duration::ZERO,
    );
    let observation = backend.observe(cursor, query).unwrap();
    let cancel = observation.cancellation_token();
    let _updates = observation.subscribe_updates();
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.evaluation.cursor, Time::zero());
    assert!(
        matches!(&snapshot.evaluation.state, State::Ready(Value::Frames(frames)) if frames.is_empty())
    );
    drop(observation);
    assert!(cancel.is_cancelled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_source_time_does_not_require_a_schema_service() {
    let node = test_node("no_schema", false).await;
    let publisher = node.publisher::<u64>("raw").build().await.unwrap();
    let connection = Connection {
        backend: Arc::new(Live::new(node.clone(), LiveRetention::default())),
        cursor: CursorHandle::new(Cursor::Live),
    };
    let mut observation = topic::<u64>("raw")
        .latest()
        .observe(&connection, "/")
        .unwrap();
    let mut dynamic = dynamic("raw").latest().observe(&connection, "/").unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            publisher.publish(node.clock().now(), &42).await.unwrap();
            if observation
                .snapshot()
                .unwrap()
                .is_some_and(|sample| sample.value == 42)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(dynamic.snapshot().is_err());
    let mut schemas = node
        .service_server::<GetSchema>("~get_schema")
        .build()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(6), async {
        while !dynamic.snapshot().is_ok_and(|records| !records.is_empty()) {
            tokio::select! {
                request = schemas.take_request_async() => reply_schema::<u64>(request.unwrap()),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {},
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_discards_schema_discovery_from_a_replaced_publisher() {
    let node = test_node("query_schema_swap", false).await;
    let mut schemas = node
        .service_server::<GetSchema>("~get_schema")
        .build()
        .await
        .unwrap();
    let stale = node.publisher::<u64>("schema_swap").build().await.unwrap();
    let connection = Connection {
        backend: Arc::new(Live::new(node.clone(), LiveRetention::default())),
        cursor: CursorHandle::new(Cursor::Live),
    };
    let mut observation = dynamic("schema_swap")
        .latest()
        .observe(&connection, "/")
        .unwrap();
    let stale_request = tokio::time::timeout(Duration::from_secs(2), schemas.take_request_async())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stale_request.message().root_type_name, u64::type_name());
    drop(stale);
    let fresh = node
        .publisher::<String>("schema_swap")
        .build()
        .await
        .unwrap();
    // Replacement must start discovery before the stale request times out.
    let request = tokio::time::timeout(Duration::from_secs(2), schemas.take_request_async())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.message().root_type_name, String::type_name());
    reply_schema::<u64>(stale_request);
    reply_schema::<String>(request);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            fresh
                .publish(node.clock().now(), &"fresh".to_owned())
                .await
                .unwrap();
            if let Ok(samples) = observation.snapshot()
                && let Some(sample) = samples.last()
            {
                assert_eq!(
                    ros_z_debug::dynamic_payload_to_json(&sample.value, Default::default()),
                    "fresh"
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_join_holds_older_row_without_ui_and_fixed_cursor_accepts_late_data() {
    let node = test_node("query_test", true).await;
    let images = node.publisher::<Stamped>("images").build().await.unwrap();
    let detections = node
        .publisher::<Stamped>("detections")
        .build()
        .await
        .unwrap();
    let backend = Arc::new(Live::new(Arc::clone(&node), LiveRetention::default()));
    let cursor = CursorHandle::new(Cursor::At(Time::from_nanos(20)));
    let connection = Connection {
        backend,
        cursor: cursor.clone(),
    };
    let mut quiet_invalid = topic::<Stamped>("images")
        .timestamp(".missing")
        .unwrap()
        .latest()
        .observe(&connection, "/")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while quiet_invalid.snapshot().is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let image = topic::<Stamped>("images").timestamp(".time").unwrap();
    let mut typed = image.latest().observe(&connection, "/").unwrap();
    let mut query = frame(image.source());
    let detection = query.require(
        topic::<Stamped>("detections")
            .timestamp(".time")
            .unwrap()
            .exact(),
    );
    let mut observation = query.observe(&connection, "/").unwrap();
    let mut updates = observation.raw().subscribe_updates();
    let selected_time = |observation: &mut FrameObservation| {
        observation
            .snapshot()
            .unwrap()
            .and_then(|frame| frame.time())
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while selected_time(&mut observation) != Some(Time::from_nanos(10)) {
            publish_stamped(&images, 10, 100, 1).await;
            publish_stamped(&detections, 10, 500, 2).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut typed_updates = typed.raw().subscribe_updates();
    publish_stamped(&images, 20, 200, 3).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while typed
            .snapshot()
            .unwrap()
            .is_none_or(|record| record.value.time != Time::from_nanos(20))
        {
            typed_updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(selected_time(&mut observation), Some(Time::from_nanos(10)));
    publish_stamped(&detections, 20, 900, 4).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while selected_time(&mut observation) != Some(Time::from_nanos(20)) {
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let snapshot = observation.raw().snapshot();
    let selected = observation.snapshot().unwrap().unwrap();
    assert_eq!(
        selected.get(detection).unwrap().unwrap().source_time,
        Time::from_nanos(900)
    );
    assert!(
        selected
            .get(frame(image.source()).include(image.latest()))
            .is_err()
    );
    let latest = typed.snapshot().unwrap().unwrap();
    assert_eq!(latest.source_time, Time::from_nanos(200));
    assert_eq!(latest.effective_time, Time::from_nanos(20));
    assert!(quiet_invalid.snapshot().is_err());
    assert!(
        selected.diagnostics().is_empty(),
        "invalid projections cannot poison another index"
    );
    drop(quiet_invalid);
    cursor.set(Cursor::At(Time::from_nanos(10)));
    assert!(!observation.raw().is_current(&snapshot));
    assert_eq!(selected_time(&mut observation), Some(Time::from_nanos(10)));
    assert_eq!(
        typed.snapshot().unwrap().unwrap().effective_time,
        Time::from_nanos(10)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_fallback_follows_presence_even_while_another_schema_is_unavailable() {
    let node = test_node("fallback_live_test", true).await;
    let fallback = node.publisher::<u64>("fallback").build().await.unwrap();
    // This publisher sorts first, but deliberately has no schema service.
    node.graph()
        .add_local_entity(Entity::Endpoint(EndpointEntity {
            id: 999,
            node: NodeEntity::new(node.graph().zid, 999, "absent_schema".into(), "/".into()),
            kind: EndpointKind::Publisher,
            topic: "/aaa_missing_schema".into(),
            type_info: bool::type_info(),
            qos: Default::default(),
        }))
        .unwrap();
    let backend = Arc::new(Live::new(Arc::clone(&node), LiveRetention::default()));
    let catalog = backend.topics();
    let source = Source::first_present([
        TopicSource::new("/primary", TimeProjection::SourceTime),
        TopicSource::new("/fallback", TimeProjection::SourceTime),
    ]);
    let observation = backend
        .observe(
            CursorHandle::new(Cursor::Live),
            plan::frame(vec![source], vec![], Duration::ZERO),
        )
        .unwrap();

    async fn wait_presence(catalog: &TopicList, present: bool) {
        let mut updates = catalog.subscribe_updates();
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                updates.borrow_and_update();
                if !catalog.snapshot().loading
                    && catalog
                        .snapshot()
                        .topics
                        .iter()
                        .any(|topic| topic.name == "/primary")
                        == present
                {
                    break;
                }
                updates.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    }
    wait_presence(&catalog, false).await;
    let sample = publish_until_selected(&node, &fallback, &42, &observation).await;
    assert_eq!(sample.topic.name, "/fallback");
    let advertised = catalog.snapshot();
    assert!(advertised.error.is_none());
    assert!(
        advertised
            .topics
            .iter()
            .all(|topic| topic.schema.is_none() && topic.error.is_none()),
        "catalog contains advertisements, not feed discovery results"
    );
    assert!(
        advertised.topics.iter().any(
            |topic| topic.name == "/aaa_missing_schema" && topic.type_info == bool::type_info()
        )
    );
    let primary = node.publisher::<String>("primary").build().await.unwrap();
    wait_presence(&catalog, true).await;
    assert!(
        !matches!(&observation.snapshot().evaluation.state, State::Ready(Value::Frames(frames)) if !frames.is_empty()),
        "primary presence wins before its first sample"
    );
    let sample =
        publish_until_selected(&node, &primary, &"primary decoded".to_owned(), &observation).await;
    assert_eq!(sample.topic.name, "/primary");
    drop(primary);
    wait_presence(&catalog, false).await;
    let sample = publish_until_selected(&node, &fallback, &43, &observation).await;
    assert_eq!(sample.topic.name, "/fallback");
    let mut updates = observation.subscribe_updates();
    drop(observation);
    tokio::time::timeout(Duration::from_secs(3), async {
        while updates.changed().await.is_ok() {}
    })
    .await
    .unwrap();
}
