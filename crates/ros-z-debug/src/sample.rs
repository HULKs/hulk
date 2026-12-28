use std::sync::Arc;

use ros_z::{TypeInfo, time::Time};

/// Topic and type information for a decoded sample.
#[derive(Debug)]
#[non_exhaustive]
pub struct SampleMetadata {
    /// Topic reference originally requested by the caller.
    pub topic_reference: crate::TopicReference,
    /// Absolute topic name selected by the backend.
    pub resolved_topic: String,
    /// Type metadata discovered or declared for this topic.
    pub type_info: TypeInfo,
}

/// A decoded query result with its timestamps and publication identity.
#[derive(Debug)]
#[non_exhaustive]
pub struct SampleRecord<V> {
    /// Decoded typed value or dynamic payload.
    pub value: V,
    /// Source timestamp reported by the publisher.
    pub source_time: Time,
    /// Time used by selection/history, after the observation's timestamp projection.
    pub effective_time: Time,
    /// Zenoh transport timestamp, when present on the received sample.
    pub transport_time: Option<Time>,
    /// Original live publication identity, or a stable synthetic file-record identity for MCAP.
    pub publication_id: ros_z::pubsub::PublicationId,
    /// Metadata for the selected topic.
    pub metadata: Arc<SampleMetadata>,
}
