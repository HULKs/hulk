use std::{num::NonZeroUsize, time::Duration};

use ros_z::{
    Message,
    pubsub::QueueOverflowReporting,
    qos::{QosDurability, QosHistory, QosProfile, QosReliability},
};
use ros_z_debug::{
    ObservationPolicy,
    query::{
        TimeProjection,
        plan::{self, QueryPlan, Source, TopicSource},
    },
};

#[test]
fn query_plan_round_trip_preserves_live_policy() {
    let policy = ObservationPolicy::default()
        .with_subscriber_qos(QosProfile {
            reliability: QosReliability::BestEffort,
            durability: QosDurability::TransientLocal,
            history: QosHistory::KeepLast(NonZeroUsize::new(7).unwrap()),
            ..Default::default()
        })
        .with_subscriber_queue_capacity(NonZeroUsize::new(13).unwrap())
        .with_queue_overflow_reporting(QueueOverflowReporting::Silent);
    let source = TopicSource {
        topic: "/test".into(),
        expected_type: Some(u64::type_info()),
        projection: TimeProjection::SourceTime,
        live_policy: policy,
    };
    let plan = plan::frame(vec![Source::from(source.clone())], vec![], Duration::ZERO);
    let json = serde_json::to_string(&plan).unwrap();
    let decoded: QueryPlan = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.sources().unwrap(), vec![source]);
}

#[test]
fn missing_live_policy_uses_default() {
    let source = TopicSource::new("/test", TimeProjection::SourceTime);
    let mut json = serde_json::to_value(&source).unwrap();
    json.as_object_mut().unwrap().remove("live_policy");
    assert_eq!(serde_json::from_value::<TopicSource>(json).unwrap(), source);
}
