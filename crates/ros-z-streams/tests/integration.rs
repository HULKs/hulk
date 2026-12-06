use std::time::Duration;

use ros_z::prelude::*;
use ros_z::time::{Clock, Time};
use ros_z_streams::{
    Announcement, CreateAnnouncingPublisher, CreateFutureMapBuilder, CreateFutureQueue, QueueEvent,
};
use tokio::time::{sleep, timeout};

async fn setup_node(namespace: &str) -> zenoh::Result<(Node, Clock)> {
    let logical_clock = Clock::logical(Time::zero());
    let context = ContextBuilder::isolated_for_test()
        .with_namespace(namespace)
        .with_clock(logical_clock.clone())
        .build()
        .await?;
    let node = context.create_node("integration_test_node").build().await?;
    Ok((node, logical_clock))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn announced_payload_preserves_event_time_and_reserved_id() -> zenoh::Result<()> {
    let (node, clock) = setup_node("/test_announced_payload").await?;
    let topic = "observation";
    let publisher = node.announcing_publisher::<String>(topic).await?;
    let mut queue = node
        .create_future_subscriber::<String>(topic, Duration::ZERO)
        .await?;
    let subscriber = node.subscriber::<String>(topic).build().await?;
    let notice_subscriber = node
        .subscriber::<Announcement>(&format!("{topic}/announce"))
        .build()
        .await?;
    let receive_timeout = Duration::from_secs(2);

    let event_time = Time::from_nanos(10);
    clock.set_time(Time::from_nanos(15)).unwrap();
    let pending = publisher.announce(event_time).await?;
    assert!(matches!(
        timeout(receive_timeout, queue.recv()).await??,
        QueueEvent::Announcement
    ));
    let notice = timeout(receive_timeout, notice_subscriber.recv_with_metadata()).await??;
    assert_eq!(notice.source_time, event_time);

    clock.set_time(Time::from_nanos(20)).unwrap();
    let message = "observation".to_owned();
    pending.publish(&message).await?;

    // The queue emits data only when its publication ID matches the announcement.
    let QueueEvent::Data(queue_time, data) = timeout(receive_timeout, queue.recv()).await?? else {
        panic!("expected matching payload after announcement");
    };
    assert_eq!(data, message);
    assert_eq!(queue_time, event_time);

    let received = timeout(receive_timeout, subscriber.recv_with_metadata()).await??;
    assert_eq!(received.message, message);
    assert_eq!(received.source_time, queue_time);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_single_stream_fusion() -> zenoh::Result<()> {
    let (node, clock) = setup_node("/test_single").await?;
    let lag = Duration::from_millis(10);

    let publisher = node.announcing_publisher::<String>("stream/alpha").await?;
    let mut map = node
        .create_future_map_builder()
        .create_future_subscriber::<String>("stream/alpha", lag)
        .await?
        .build();

    let announcement = publisher.announce(Time::from_nanos(10)).await?;
    announcement.publish(&"message_10".to_string()).await?;

    // Advance clock past the safety boundary to release the data to persistent
    clock
        .set_time(Time::from_nanos(10) + lag + Duration::from_nanos(1))
        .unwrap();

    let item = map.recv().await?;

    assert!(item.persistent.contains_key(&Time::from_nanos(10)));
    assert!(item.temporary.is_empty());

    let tuple = item.persistent.get(&Time::from_nanos(10)).unwrap();
    assert_eq!(tuple.0, Some("message_10".to_string()));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_two_streams_boundary_semantics() -> zenoh::Result<()> {
    let (node, clock) = setup_node("/test_boundary").await?;
    let lag = Duration::from_millis(10);

    let publisher_alpha = node.announcing_publisher::<String>("stream/alpha").await?;
    let publisher_beta = node.announcing_publisher::<String>("stream/beta").await?;

    let mut map = node
        .create_future_map_builder()
        .create_future_subscriber::<String>("stream/alpha", lag)
        .await?
        .create_future_subscriber::<String>("stream/beta", lag)
        .await?
        .build();

    let pending_alpha = publisher_alpha.announce(Time::from_nanos(20)).await?;
    let pending_beta = publisher_beta.announce(Time::from_nanos(10)).await?;

    pending_beta.publish(&"beta_10".to_string()).await?;

    clock
        .set_time(Time::from_nanos(10) + lag + Duration::from_nanos(1))
        .unwrap();

    let item_first = map.recv().await?;

    assert!(item_first.persistent.contains_key(&Time::from_nanos(10)));
    assert!(item_first.temporary.is_empty());

    let tuple_first = item_first.persistent.get(&Time::from_nanos(10)).unwrap();
    assert_eq!(tuple_first.0, None);
    assert_eq!(tuple_first.1, Some("beta_10".to_string()));

    pending_alpha.publish(&"alpha_20".to_string()).await?;

    clock
        .set_time(Time::from_nanos(20) + lag + Duration::from_nanos(1))
        .unwrap();

    let item_second = map.recv().await?;

    assert!(item_second.persistent.contains_key(&Time::from_nanos(20)));

    let tuple_second = item_second.persistent.get(&Time::from_nanos(20)).unwrap();
    assert_eq!(tuple_second.0, Some("alpha_20".to_string()));
    assert_eq!(tuple_second.1, None);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_silent_stream_does_not_block() -> zenoh::Result<()> {
    let (node, clock) = setup_node("/test_silent").await?;
    let lag = Duration::from_millis(10);

    let publisher_alpha = node.announcing_publisher::<String>("stream/alpha").await?;
    let _publisher_beta = node.announcing_publisher::<String>("stream/beta").await?;

    let mut map = node
        .create_future_map_builder()
        .create_future_subscriber::<String>("stream/alpha", lag)
        .await?
        .create_future_subscriber::<String>("stream/beta", lag)
        .await?
        .build();

    let pending_alpha = publisher_alpha.announce(Time::from_nanos(15)).await?;
    pending_alpha.publish(&"alpha_15".to_string()).await?;

    clock
        .set_time(Time::from_nanos(15) + lag + Duration::from_nanos(1))
        .unwrap();

    let item = map.recv().await?;

    assert!(item.persistent.contains_key(&Time::from_nanos(15)));
    assert!(item.temporary.is_empty());

    let tuple = item.persistent.get(&Time::from_nanos(15)).unwrap();
    assert_eq!(tuple.0, Some("alpha_15".to_string()));
    assert_eq!(tuple.1, None);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_interleaved_fusion() -> zenoh::Result<()> {
    let (node, clock) = setup_node("/test_interleaved").await?;
    let lag = Duration::from_millis(10);

    let publisher_alpha = node.announcing_publisher::<String>("stream/alpha").await?;
    let publisher_beta = node.announcing_publisher::<String>("stream/beta").await?;

    let mut map = node
        .create_future_map_builder()
        .create_future_subscriber::<String>("stream/alpha", lag)
        .await?
        .create_future_subscriber::<String>("stream/beta", lag)
        .await?
        .build();

    let pending_alpha_30 = publisher_alpha.announce(Time::from_nanos(30)).await?;
    let pending_beta_30 = publisher_beta.announce(Time::from_nanos(30)).await?;

    sleep(Duration::from_millis(50)).await;

    pending_beta_30.publish(&"beta_30".to_string()).await?;

    // Clock is still at 0. The transit boundary (-10ms) is less than the event time (30).
    // The data safely buffers in temporary instead of leaking into persistent.
    let item_first = map.recv().await?;
    assert!(item_first.persistent.is_empty());
    assert!(item_first.temporary.contains_key(&Time::from_nanos(30)));

    clock
        .set_time(Time::from_nanos(30) + Duration::from_nanos(1))
        .unwrap();

    timeout(Duration::from_millis(500), map.recv())
        .await
        .expect_err("should not terminate");

    clock
        .set_time(Time::from_nanos(30) + lag + Duration::from_nanos(1))
        .unwrap();

    pending_alpha_30.publish(&"alpha_30".to_string()).await?;

    let item_second = map.recv().await?;

    assert!(item_second.persistent.contains_key(&Time::from_nanos(30)));
    assert!(item_second.temporary.is_empty());

    let tuple = item_second.persistent.get(&Time::from_nanos(30)).unwrap();
    assert_eq!(tuple.0, Some("alpha_30".to_string()));
    assert_eq!(tuple.1, Some("beta_30".to_string()));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn cancelled_receives_still_release_the_final_buffered_observation() -> zenoh::Result<()> {
    use std::{
        future::{Future, poll_fn},
        task::Poll,
    };
    let (node, clock) = setup_node("/test_cancelled_fusion").await?;
    let publisher = node.announcing_publisher::<String>("observation").await?;
    let mut map = node
        .create_future_map_builder()
        .create_future_subscriber::<String>("observation", Duration::from_millis(50))
        .await?
        .build();
    let stamp = Time::from_nanos(1);
    publisher
        .announce(stamp)
        .await?
        .publish(&"final observation".to_owned())
        .await?;
    let item = timeout(Duration::from_secs(2), map.recv()).await.unwrap()?;
    assert!(item.persistent.is_empty());
    assert!(item.temporary.contains_key(&stamp));

    // A 20 ms heartbeat repeatedly wins the caller's select, cancelling recv.
    // No new stream event arrives to incidentally flush the final observation.
    for millis in [0, 20, 40, 60] {
        clock
            .set_time(Time::from_nanos(millis * 1_000_000))
            .unwrap();
        let mut receive = std::pin::pin!(map.recv());
        let result = poll_fn(|cx| Poll::Ready(receive.as_mut().poll(cx))).await;
        if millis < 60 {
            assert!(result.is_pending());
        } else {
            let Poll::Ready(item) = result else {
                panic!("cancellation postponed the safety deadline past 60 ms");
            };
            let item = item?;
            assert_eq!(
                item.persistent[&stamp].0.as_deref(),
                Some("final observation")
            );
            assert!(item.temporary.is_empty());
        }
    }
    Ok(())
}
