use std::{sync::Arc, time::Duration};

use ros_z::{context::ContextBuilder, dynamic::GetSchema, time::Time};
use ros_z_debug::{
    dynamic_payload_to_json,
    query::{Connection, Cursor, CursorHandle, Live, LiveRetention, dynamic, topic},
};

async fn wait_until(mut check: impl FnMut() -> bool) {
    // Finish before the three-second schema discovery timeout can mask a missed cancellation.
    tokio::time::timeout(Duration::from_secs(2), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("observation did not reach expected state");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_latest_and_dynamic_window_share_a_namespaced_subscription() -> ros_z_debug::Result<()>
{
    let context = ContextBuilder::isolated_for_test().build().await?;
    let node = Arc::new(context.create_node("observer").build().await?);
    let connection = Connection {
        backend: Arc::new(Live::new(node.clone(), LiveRetention::default())),
        cursor: CursorHandle::new(Cursor::At(Time::from_nanos(30))),
    };
    let mut typed = topic::<String>("text")
        .latest()
        .observe(&connection, "/alpha")?;
    let mut window = dynamic("/alpha/text")
        .window(Duration::from_nanos(15))
        .observe(&connection, "/beta")?;
    let publisher = node.publisher::<String>("/alpha/text").build().await?;
    assert!(
        publisher
            .wait_for_subscribers(1, Duration::from_secs(3))
            .await
    );
    for (time, text) in [(10, "old"), (20, "hello"), (30, "goodbye")] {
        publisher
            .publish(Time::from_nanos(time), &text.to_owned())
            .await?;
        wait_until(|| {
            typed
                .snapshot()
                .unwrap()
                .is_some_and(|sample| sample.value == text)
        })
        .await;
    }
    let latest = typed.snapshot()?.unwrap();
    assert_eq!(latest.metadata.resolved_topic, "/alpha/text");
    assert_eq!(latest.publication_id.sequence_number(), 2);
    wait_until(|| window.snapshot().is_ok_and(|records| records.len() == 2)).await;
    let records = window.snapshot()?;
    assert_eq!(records[0].source_time, Time::from_nanos(20));
    assert_eq!(records[1].metadata.resolved_topic, "/alpha/text");
    assert_eq!(
        dynamic_payload_to_json(&records[0].value, Default::default()),
        "hello"
    );
    assert_eq!(
        dynamic_payload_to_json(&records[1].value, Default::default()),
        "goodbye"
    );
    drop(typed);
    let next = Time::from_nanos(40);
    connection.cursor.advance(next);
    publisher.publish(next, &"still live".to_owned()).await?;
    wait_until(|| {
        window
            .snapshot()
            .unwrap()
            .last()
            .is_some_and(|record| record.source_time == next)
    })
    .await;
    let records = window.snapshot()?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].source_time, Time::from_nanos(30));
    assert_eq!(
        dynamic_payload_to_json(&records[1].value, Default::default()),
        "still live"
    );
    drop(window);
    wait_until(|| publisher.subscriber_count() == 0).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_observation_cancels_in_flight_dynamic_schema_discovery() -> ros_z_debug::Result<()>
{
    let context = ContextBuilder::isolated_for_test().build().await?;
    let node = Arc::new(
        context
            .create_node("stalled")
            .without_schema_service()
            .build()
            .await?,
    );
    let _publisher = node.publisher::<u64>("data").build().await?;
    let mut service = node
        .service_server::<GetSchema>("~get_schema")
        .build()
        .await?;
    let connection = Connection {
        backend: Arc::new(Live::new(node.clone(), LiveRetention::default())),
        cursor: CursorHandle::new(Cursor::Live),
    };
    let observation = dynamic("data").latest().observe(&connection, "/")?;
    let _request = tokio::time::timeout(Duration::from_secs(3), service.take_request_async())
        .await
        .unwrap()
        .unwrap();
    let clients = || {
        node.graph()
            .lock()
            .clients_named("/stalled/get_schema")
            .count()
    };
    assert_eq!(clients(), 1);
    drop(observation);
    wait_until(|| clients() == 0).await;
    Ok(())
}

#[test]
fn namespace_projection_keeps_global_topics_qualified() {
    let projected = ros_z_debug::TopicProjection::project("alpha", ["/alpha/foo", "/diagnostics"])
        .expect("topics should project");

    assert!(projected.iter().any(|topic| topic.display_name == "foo"));
    assert!(
        projected
            .iter()
            .any(|topic| topic.display_name == "/diagnostics")
    );
}
