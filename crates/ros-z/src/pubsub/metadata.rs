use std::{fmt::Display, ops::Deref};

use zenoh::sample::Sample;

use crate::attachment::{Attachment, EndpointGlobalId};
use crate::error::WireError;
use crate::error::{Error, Result};
use crate::message::WireDecoder;
use crate::time::Time;

/// A deserialized message together with the transport and source timestamps seen
/// by the receiver.
#[derive(Debug, Clone)]
pub struct Received<T> {
    pub message: T,
    pub transport_time: Option<Time>,
    pub source_time: Time,
    pub sequence_number: i64,
    pub source_global_id: EndpointGlobalId,
}

/// Unique identifier for one publication emitted by a specific publisher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PublicationId {
    endpoint_global_id: EndpointGlobalId,
    sequence_number: i64,
}

impl PublicationId {
    pub(crate) fn new(endpoint_global_id: EndpointGlobalId, sequence_number: i64) -> Self {
        Self {
            endpoint_global_id,
            sequence_number,
        }
    }

    pub fn endpoint_global_id(&self) -> EndpointGlobalId {
        self.endpoint_global_id
    }

    pub fn sequence_number(&self) -> i64 {
        self.sequence_number
    }
}

impl Display for PublicationId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if f.alternate() {
            write!(f, "{:#}#{}", self.endpoint_global_id, self.sequence_number)
        } else {
            write!(f, "{}#{}", self.endpoint_global_id, self.sequence_number)
        }
    }
}

pub(super) fn publication_id_from_sample(sample: &Sample) -> Option<PublicationId> {
    sample
        .attachment()
        .and_then(|raw| Attachment::try_from(raw).ok())
        .map(|attachment| {
            PublicationId::new(attachment.source_global_id, attachment.sequence_number)
        })
}

impl<T> Received<T> {
    pub(crate) fn decode_sample<C>(sample: &Sample) -> Result<Self>
    where
        C: for<'a> WireDecoder<Input<'a> = &'a [u8], Output = T>,
    {
        let payload = sample.payload().to_bytes();
        let message = C::deserialize(&payload)
            .map_err(|source| Error::decode(std::any::type_name::<T>(), source))?;
        Self::try_from_sample(sample, message)
    }

    /// Decode the required publication metadata without decoding the payload.
    pub fn try_from_sample(sample: &Sample, message: T) -> Result<Self> {
        let transport_time = sample
            .timestamp()
            .map(|ts| Time::from_wallclock(ts.get_time().to_system_time()));

        let attachment = {
            let raw = sample
                .attachment()
                .ok_or(WireError::MissingSampleAttachment)?;

            Attachment::try_from(raw)
                .map_err(|source| Error::from(WireError::SampleAttachmentDecode { source }))?
        };

        Ok(Self {
            message,
            transport_time,
            source_time: attachment.source_time(),
            sequence_number: attachment.sequence_number,
            source_global_id: attachment.source_global_id,
        })
    }

    pub fn message(&self) -> &T {
        &self.message
    }

    pub fn into_message(self) -> T {
        self.message
    }

    /// Return the publication id carried in transport attachment metadata.
    pub fn publication_id(&self) -> PublicationId {
        PublicationId::new(self.source_global_id, self.sequence_number)
    }
}

impl<T> Deref for Received<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.message
    }
}

impl<T: PartialEq> PartialEq<T> for Received<T> {
    fn eq(&self, other: &T) -> bool {
        self.message == *other
    }
}

impl<T: PartialEq> PartialEq for Received<T> {
    fn eq(&self, other: &Self) -> bool {
        self.message == other.message
            && self.transport_time == other.transport_time
            && self.source_time == other.source_time
            && self.sequence_number == other.sequence_number
            && self.source_global_id == other.source_global_id
    }
}

#[cfg(test)]
mod tests {
    use super::PublicationId;
    use crate::EndpointGlobalId;

    #[test]
    fn publication_id_display_formats_full_endpoint_and_sequence_number() {
        let publication_id = PublicationId::new(
            EndpointGlobalId::from([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
            42,
        );

        assert_eq!(
            publication_id.to_string(),
            "0102030405060708090a0b0c0d0e0f10#42"
        );
    }

    #[test]
    fn publication_id_alternate_display_formats_compact_endpoint_and_sequence_number() {
        let publication_id = PublicationId::new(
            EndpointGlobalId::from([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
            42,
        );

        assert_eq!(format!("{publication_id:#}"), "01020304…0d0e0f10#42");
    }
}
