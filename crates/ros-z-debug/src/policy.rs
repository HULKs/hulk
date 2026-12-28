use std::num::NonZeroUsize;

use ros_z::{pubsub::QueueOverflowReporting, qos::QosProfile};
use serde::{Deserialize, Serialize};

/// Live subscriber settings serialized in query plans.
///
/// By default, durability follows the discovered publishers. The live backend
/// uses [`crate::query::LiveRetention`] for its shared history; query selections
/// determine which samples are returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObservationPolicy {
    subscriber_qos: Option<QosProfile>,
    subscriber_queue_capacity: Option<NonZeroUsize>,
    queue_overflow_reporting: QueueOverflowReporting,
}

impl Default for ObservationPolicy {
    fn default() -> Self {
        Self {
            subscriber_qos: None,
            subscriber_queue_capacity: None,
            queue_overflow_reporting: QueueOverflowReporting::Warn,
        }
    }
}

impl ObservationPolicy {
    /// Optional advertised subscriber QoS override.
    ///
    /// `None` selects transient-local durability when at least one publisher is
    /// discovered and all discovered publishers offer it; otherwise it selects
    /// volatile durability. Other QoS settings keep their defaults. Topic
    /// observations reevaluate this when publishers change.
    pub fn subscriber_qos(self) -> Option<QosProfile> {
        self.subscriber_qos
    }

    /// Optional local subscriber queue capacity override.
    ///
    /// `None` means the local queue capacity is derived from the effective
    /// subscriber QoS history depth.
    pub fn subscriber_queue_capacity(self) -> Option<NonZeroUsize> {
        self.subscriber_queue_capacity
    }

    /// Local subscriber queue overflow reporting level.
    pub fn queue_overflow_reporting(self) -> QueueOverflowReporting {
        self.queue_overflow_reporting
    }

    /// Override the advertised subscriber QoS.
    ///
    /// This affects subscription matching and QoS metadata. It does not set the
    /// local callback-to-receiver queue capacity unless that capacity is left
    /// derived from QoS.
    pub fn with_subscriber_qos(mut self, qos: QosProfile) -> Self {
        self.subscriber_qos = Some(qos);
        self
    }

    /// Override the local subscriber callback-to-receiver queue capacity.
    ///
    /// This does not change advertised subscriber QoS. When unset, the local
    /// queue capacity is derived from the effective QoS history depth.
    pub fn with_subscriber_queue_capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.subscriber_queue_capacity = Some(capacity);
        self
    }

    /// Override local subscriber queue overflow reporting.
    ///
    /// This controls log output only. Overflow still drops the oldest queued
    /// sample and does not alter subscriber QoS.
    pub fn with_queue_overflow_reporting(mut self, reporting: QueueOverflowReporting) -> Self {
        self.queue_overflow_reporting = reporting;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use ros_z::pubsub::QueueOverflowReporting;

    use crate::ObservationPolicy;

    #[test]
    fn default_policy_preserves_current_behavior() {
        let policy = ObservationPolicy::default();

        assert!(policy.subscriber_qos().is_none());
        assert!(policy.subscriber_queue_capacity().is_none());
        assert_eq!(
            policy.queue_overflow_reporting(),
            QueueOverflowReporting::Warn
        );
    }

    #[test]
    fn overrides_are_permissive_and_independent() {
        let qos = ros_z::qos::QosProfile {
            reliability: ros_z::qos::QosReliability::BestEffort,
            ..Default::default()
        };
        let queue_capacity = NonZeroUsize::new(7).unwrap();

        let policy = ObservationPolicy::default()
            .with_subscriber_qos(qos)
            .with_subscriber_queue_capacity(queue_capacity)
            .with_queue_overflow_reporting(QueueOverflowReporting::Silent);

        assert_eq!(policy.subscriber_qos(), Some(qos));
        assert_eq!(policy.subscriber_queue_capacity(), Some(queue_capacity));
        assert_eq!(
            policy.queue_overflow_reporting(),
            QueueOverflowReporting::Silent
        );
    }
}
