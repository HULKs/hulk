use super::{Backend, CursorHandle, RawRecord, TopicInfo, query_error};
use crate::{Result, SampleMetadata, SampleRecord, TopicReference};
use ros_z::{Message, message::WireDecoder, pubsub::Received};
use std::sync::Arc;

#[derive(Clone)]
pub struct Connection {
    pub backend: Arc<dyn Backend>,
    pub cursor: CursorHandle,
}

pub fn decode_record<T: Message>(
    record: &RawRecord,
    topic: &TopicInfo,
) -> Result<Arc<SampleRecord<T>>> {
    if topic.type_info != T::type_info() {
        return Err(query_error(format!(
            "{}: recorded schema does not match {}",
            topic.name,
            T::type_name()
        )));
    }
    let value = T::Codec::deserialize(&record.data).map_err(query_error)?;
    Ok(wrap_record(
        record,
        topic,
        TopicReference::new(&topic.name)?,
        value,
    ))
}

pub(super) fn wrap_record<T>(
    record: &RawRecord,
    topic: &TopicInfo,
    topic_reference: TopicReference,
    value: T,
) -> Arc<SampleRecord<T>> {
    let (publisher, sequence) = record.publication.unwrap_or(([0; 16], record.id as i64));
    Arc::new(SampleRecord {
        value,
        source_time: record.source_time,
        effective_time: record.time,
        transport_time: record.log_time,
        publication_id: Received {
            message: (),
            transport_time: record.log_time,
            source_time: record.source_time,
            sequence_number: sequence,
            source_global_id: publisher.into(),
        }
        .publication_id(),
        metadata: Arc::new(SampleMetadata {
            topic_reference,
            resolved_topic: topic.name.clone(),
            type_info: topic.type_info.clone(),
        }),
    })
}
