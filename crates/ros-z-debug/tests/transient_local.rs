use std::{sync::Arc, time::Duration};

use ros_z::{
    context::ContextBuilder,
    qos::{QosDurability, QosProfile},
};
use ros_z_debug::{
    dynamic_payload_to_json,
    query::{
        Connection, Cursor, CursorHandle, Live, LiveRetention, TimeProjection, dynamic,
        plan::{self, State, TopicSource, Value},
        topic,
    },
};

fn connection(node: Arc<ros_z::node::Node>) -> Connection {
    Connection {
        backend: Arc::new(Live::new(node, LiveRetention::default())),
        cursor: CursorHandle::new(Cursor::Live),
    }
}

async fn wait_until(mut check: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("observation should reach the expected state");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observations_replay_retained_values_unless_overridden() -> ros_z_debug::Result<()> {
    let context = ContextBuilder::isolated_for_test().build().await?;
    let robot = context.create_node("robot").build().await?;
    let twix = Arc::new(context.create_node("twix").build().await?);
    let publisher = robot
        .publisher::<i32>("layout")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;
    assert!(
        publisher
            .publish_if_subscribed(robot.clock().now(), || async { 42 })
            .await?
    );
    let connection = connection(twix);
    let mut typed = topic::<i32>("layout")
        .latched()
        .latest()
        .observe(&connection, "/")?;
    let mut dynamic = dynamic("layout").latest().observe(&connection, "/")?;
    let mut source = TopicSource::new("/layout", TimeProjection::SourceTime);
    source.live_policy = source
        .live_policy
        .with_subscriber_qos(QosProfile::default());
    let volatile = connection.backend.observe(
        connection.cursor.clone(),
        plan::frame(vec![source.into()], vec![], Duration::ZERO),
    )?;

    wait_until(|| {
        typed
            .snapshot()
            .unwrap()
            .is_some_and(|record| record.value == 42)
            && dynamic.snapshot().is_ok_and(|samples| {
                samples.last().is_some_and(|record| {
                    dynamic_payload_to_json(&record.value, Default::default()) == 42
                })
            })
            && publisher.subscriber_count() == 3
    })
    .await;
    assert_eq!(
        robot
            .graph()
            .lock()
            .subscriptions_on("/layout")
            .filter(|endpoint| {
                QosProfile::try_from(endpoint.qos).unwrap().durability == QosDurability::Volatile
            })
            .count(),
        1
    );
    let source_time = || match &volatile.snapshot().evaluation.state {
        State::Ready(Value::Frames(frames)) => {
            frames.first().map(|frame| frame.primary.record.source_time)
        }
        _ => None,
    };
    assert!(source_time().is_none());
    let now = robot.clock().now();
    publisher.publish(now, &43).await?;
    wait_until(|| source_time() == Some(now)).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observations_adapt_durability_when_publishers_change() -> ros_z_debug::Result<()> {
    let context = ContextBuilder::isolated_for_test().build().await?;
    let robot = context.create_node("robot").build().await?;
    let twix = Arc::new(context.create_node("twix").build().await?);
    let connection = connection(twix);
    let mut typed = topic::<i32>("layout").latest().observe(&connection, "/")?;
    let mut dynamic = dynamic("layout").latest().observe(&connection, "/")?;
    let mut received = |value| {
        typed
            .snapshot()
            .unwrap()
            .is_some_and(|record| record.value == value)
            && dynamic.snapshot().is_ok_and(|samples| {
                samples.last().is_some_and(|record| {
                    dynamic_payload_to_json(&record.value, Default::default()) == value
                })
            })
    };

    let subscriptions_have_durability = |durability| {
        let graph = robot.graph().lock();
        let subscriptions = graph.subscriptions_on("/layout").collect::<Vec<_>>();
        subscriptions.len() == 1
            && subscriptions.iter().all(|endpoint| {
                QosProfile::try_from(endpoint.qos).unwrap().durability == durability
            })
    };
    let volatile = robot.publisher::<i32>("layout").build().await?;
    wait_until(|| subscriptions_have_durability(QosDurability::Volatile)).await;

    let retained = robot
        .publisher::<i32>("layout")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;
    drop(volatile);
    retained.publish(robot.clock().now(), &2).await?;
    wait_until(|| subscriptions_have_durability(QosDurability::TransientLocal) && received(2))
        .await;

    let volatile = robot.publisher::<i32>("layout").build().await?;
    wait_until(|| subscriptions_have_durability(QosDurability::Volatile)).await;
    volatile.publish(robot.clock().now(), &3).await?;
    wait_until(|| received(3)).await;
    Ok(())
}
