//! Timestamp-indexed, capacity-bounded message cache.
//!
//! [`Cache`](crate::cache::Cache) retains a sliding window of received messages
//! and lets callers query them by time.
//!
//! # Stamp strategies
//!
//! Two indexing strategies are available, selected at build time:
//!
//! - **[`SourceStamp`]** (default) - indexes by the source time in the ROS-Z
//!   attachment.
//! - **[`ExtractorStamp`]** - indexes by a user-supplied closure, for example
//!   to use `header.stamp` from the message instead.
//!
//! Query bounds must use the same timeline as the indexed timestamps.
//!
//! # Example
//!
//! ```rust,ignore
//! use ros_z::prelude::*;
//! use std::time::Duration;
//!
//! # async fn example() -> ros_z::Result<()> {
//! let context = ContextBuilder::default().build().await?;
//! let node = context.create_node("cache_demo").build().await?;
//! let cache = node.subscriber::<String>("/chatter").cache(200).build().await?;
//!
//! // Publishers must use this context's clock timeline for these query bounds.
//! let now = context.clock().now();
//! let window = cache.get_interval(now - Duration::from_millis(100), now);
//! # Ok(())
//! # }
//! ```

use parking_lot::RwLock;
use std::collections::{BTreeMap, VecDeque};
use std::marker::PhantomData;
use std::sync::Arc;
use tracing::{debug, error};

use crate::Result;
use crate::message::{SerdeCdrCodec, WireDecoder};
use crate::pubsub::{Received, SubscriberBuilder};
use crate::time::Time;

// ---------------------------------------------------------------------------
// Stamp strategy markers
// ---------------------------------------------------------------------------

/// Index by the ROS-Z attachment source time.
pub struct SourceStamp;

/// Index by an application-supplied extractor closure.
///
/// The closure receives a reference to the deserialized message and returns a
/// `Time` representing its logical timestamp (e.g. `header.stamp`).
pub struct ExtractorStamp<T, F, O>(pub(crate) F, pub(crate) PhantomData<(T, O)>)
where
    F: Fn(&T) -> O,
    O: Into<Time>;

// ---------------------------------------------------------------------------
// CacheInner — shared mutable state
// ---------------------------------------------------------------------------

/// Internal cache storage — public for benchmarks only.
#[doc(hidden)]
pub struct CacheInner<T> {
    entries: BTreeMap<Time, VecDeque<Arc<T>>>,
    capacity: usize,
    len: usize,
}

impl<T> CacheInner<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            capacity,
            len: 0,
        }
    }

    pub fn insert(&mut self, stamp: Time, message: T) {
        if self.capacity == 0 {
            return;
        }

        self.entries
            .entry(stamp)
            .or_default()
            .push_back(Arc::new(message));
        self.len += 1;

        while self.len > self.capacity {
            let Some(mut oldest) = self.entries.first_entry() else {
                break;
            };

            let bucket = oldest.get_mut();
            if bucket.pop_front().is_some() {
                self.len -= 1;
            }
            if bucket.is_empty() {
                oldest.remove_entry();
            }
        }
    }

    pub fn get_interval(&self, t_start: Time, t_end: Time) -> Vec<Arc<T>> {
        if t_start > t_end {
            return Vec::new();
        }

        self.entries
            .range(t_start..=t_end)
            .flat_map(|(_, bucket)| bucket.iter().map(Arc::clone))
            .collect()
    }

    pub fn get_before(&self, t: Time) -> Option<Arc<T>> {
        self.get_before_with_stamp(t).map(|(_, value)| value)
    }

    pub fn get_before_with_stamp(&self, t: Time) -> Option<(Time, Arc<T>)> {
        self.entries
            .range(..=t)
            .next_back()
            .and_then(|(stamp, bucket)| bucket.back().map(|value| (*stamp, Arc::clone(value))))
    }

    pub fn get_exact(&self, t: Time) -> Option<Arc<T>> {
        self.entries
            .get(&t)
            .and_then(|bucket| bucket.back().map(Arc::clone))
    }

    pub fn get_after(&self, t: Time) -> Option<Arc<T>> {
        self.get_after_with_stamp(t).map(|(_, value)| value)
    }

    pub fn get_after_with_stamp(&self, t: Time) -> Option<(Time, Arc<T>)> {
        self.entries
            .range(t..)
            .next()
            .and_then(|(stamp, bucket)| bucket.front().map(|value| (*stamp, Arc::clone(value))))
    }

    pub fn get_nearest_with_stamp(&self, t: Time) -> Option<(Time, Arc<T>)> {
        let before = self.get_before_with_stamp(t);
        let after = self.get_after_with_stamp(t);
        match (before, after) {
            (None, Some((k, v))) => Some((k, v)),
            (Some((k, v)), None) => Some((k, v)),
            (Some((kb, vb)), Some((ka, va))) => {
                let dist_before = t.duration_since(kb);
                let dist_after = ka.duration_since(t);
                // On a tie prefer earlier (before) timestamp.
                if dist_after < dist_before {
                    Some((ka, va))
                } else {
                    Some((kb, vb))
                }
            }
            (None, None) => None,
        }
    }

    pub fn get_latest_with_stamp(&self) -> Option<(Time, Arc<T>)> {
        let (time, values) = self.entries.iter().next_back()?;

        Some((*time, values.back()?.clone()))
    }

    pub fn get_nearest(&self, t: Time) -> Option<Arc<T>> {
        self.get_nearest_with_stamp(t).map(|(_, value)| value)
    }

    pub fn get_latest(&self) -> Option<Arc<T>> {
        self.entries.values().next_back()?.back().cloned()
    }

    pub fn earliest_stamp(&self) -> Option<Time> {
        self.entries.keys().next().copied()
    }

    pub fn latest_stamp(&self) -> Option<Time> {
        self.entries.keys().next_back().copied()
    }

    pub fn latest_stamp_at_or_before(&self, t: Time) -> Option<Time> {
        self.entries
            .range(..=t)
            .next_back()
            .map(|(stamp, _)| *stamp)
    }

    pub fn latest_stamp_before(&self, t: Time) -> Option<Time> {
        self.entries.range(..t).next_back().map(|(stamp, _)| *stamp)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.len = 0;
    }
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

/// A timestamp-indexed, capacity-bounded sliding-window cache of received
/// messages.
///
/// Built via [`CacheBuilder`], created through
/// `node.subscriber::<T>(topic).cache(capacity)`.
///
/// Messages are stored as [`Arc<T>`] so query methods return shared references
/// without deep-copying the message payload.
///
/// Dropping `Cache` automatically deregisters the underlying Zenoh subscriber.
pub struct Cache<T> {
    inner: Arc<RwLock<CacheInner<T>>>,
    _raw_subscriber_task: tokio::task::JoinHandle<()>,
}

impl<T> Drop for Cache<T> {
    fn drop(&mut self) {
        self._raw_subscriber_task.abort();
    }
}

impl<T> Cache<T> {
    /// All messages with timestamp in `[t_start, t_end]`, inclusive, ordered
    /// by timestamp ascending. Messages sharing the same timestamp are returned
    /// in insertion order.
    ///
    /// Returns `Arc<T>` handles — no deep copy of message payload. If
    /// `t_start > t_end` the result is always empty (no panic).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let window = cache.get_interval(camera_stamp - Duration::from_millis(100), camera_stamp);
    /// ```
    pub fn get_interval<TStart, TEnd>(&self, t_start: TStart, t_end: TEnd) -> Vec<Arc<T>>
    where
        TStart: Into<Time>,
        TEnd: Into<Time>,
    {
        let t_start = t_start.into();
        let t_end = t_end.into();
        if t_start > t_end {
            return Vec::new();
        }
        let inner = self.inner.read();
        inner.get_interval(t_start, t_end)
    }

    /// The most recent message with timestamp ≤ `t`, or `None` if the cache is
    /// empty or all messages are strictly after `t`.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let latest = cache.get_before(camera_stamp);
    /// ```
    pub fn get_before<TStamp>(&self, t: TStamp) -> Option<Arc<T>>
    where
        TStamp: Into<Time>,
    {
        let t = t.into();
        let inner = self.inner.read();
        inner.get_before(t)
    }

    /// Like [`Self::get_before`], including the selected cache timestamp.
    pub fn get_before_with_stamp<TStamp>(&self, t: TStamp) -> Option<(Time, Arc<T>)>
    where
        TStamp: Into<Time>,
    {
        self.inner.read().get_before_with_stamp(t.into())
    }

    /// The earliest message with timestamp ≥ `t`, or `None` if the cache is
    /// empty or all messages are strictly before `t`.
    ///
    /// If multiple messages share the selected timestamp, the earliest inserted
    /// message at that timestamp is returned.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let next = cache.get_after(camera_timestamp);
    /// ```
    pub fn get_after<TStamp>(&self, t: TStamp) -> Option<Arc<T>>
    where
        TStamp: Into<Time>,
    {
        let t = t.into();
        let inner = self.inner.read();
        inner.get_after(t)
    }

    /// Like [`Self::get_after`], including the selected cache timestamp.
    pub fn get_after_with_stamp<TStamp>(&self, t: TStamp) -> Option<(Time, Arc<T>)>
    where
        TStamp: Into<Time>,
    {
        self.inner.read().get_after_with_stamp(t.into())
    }

    /// The message whose timestamp is nearest to `t` (either side).
    ///
    /// When two messages are equidistant, the one with the earlier (before)
    /// timestamp is returned.
    ///
    /// For duplicate timestamps, the selected bucket is stable: the latest
    /// inserted message is used for the before/exact side and the earliest
    /// inserted message is used for the after side.
    ///
    /// Returns `None` if the cache is empty.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let nearest_imu = cache.get_nearest(camera_stamp);
    /// ```
    pub fn get_nearest<TStamp>(&self, t: TStamp) -> Option<Arc<T>>
    where
        TStamp: Into<Time>,
    {
        let t = t.into();
        let inner = self.inner.read();
        inner.get_nearest(t)
    }

    /// The nearest message together with the timestamp used to index it.
    ///
    /// Selection semantics match [`Cache::get_nearest`].
    pub fn get_nearest_with_stamp<TStamp>(&self, t: TStamp) -> Option<(Time, Arc<T>)>
    where
        TStamp: Into<Time>,
    {
        let t = t.into();
        let inner = self.inner.read();
        inner.get_nearest_with_stamp(t)
    }

    pub fn get_latest_with_stamp(&self) -> Option<(Time, Arc<T>)> {
        self.inner.read().get_latest_with_stamp()
    }

    pub fn get_latest(&self) -> Option<Arc<T>> {
        self.inner.read().get_latest()
    }

    /// Timestamp of the oldest cached message, or `None` if empty.
    pub fn earliest_stamp(&self) -> Option<Time> {
        self.inner.read().earliest_stamp()
    }

    /// Timestamp of the newest cached message, or `None` if empty.
    pub fn latest_stamp(&self) -> Option<Time> {
        self.inner.read().latest_stamp()
    }

    /// Number of messages currently in the cache.
    pub fn len(&self) -> usize {
        self.inner.read().len()
    }

    /// `true` if the cache holds no messages.
    pub fn is_empty(&self) -> bool {
        self.inner.read().is_empty()
    }

    /// Remove all messages from the cache.
    pub fn clear(&self) {
        self.inner.write().clear();
    }
}

// ---------------------------------------------------------------------------
// CacheBuilder
// ---------------------------------------------------------------------------

/// Builder for [`Cache<T>`].
///
/// Created by `node.subscriber::<T>(topic).cache(capacity)`.
/// Use [`with_stamp`](CacheBuilder::with_stamp) to switch from the default
/// ROS-Z attachment source time to an application-level extractor.
pub struct CacheBuilder<T, S = SerdeCdrCodec<T>, Stamp = SourceStamp> {
    pub(crate) sub_builder: SubscriberBuilder<T, S>,
    capacity: usize,
    stamp: Stamp,
}

impl<T, S> SubscriberBuilder<T, S>
where
    S: for<'a> WireDecoder<Input<'a> = &'a [u8], Output = T>,
{
    /// Build a timestamp-indexed cache from this subscriber builder.
    ///
    /// `capacity` is the maximum number of messages retained by the cache. A
    /// capacity of `0` keeps the subscriber alive but stores no messages. By
    /// default, samples are indexed by their ROS-Z attachment source time; call
    /// [`CacheBuilder::with_stamp`] to use an application-level timestamp such
    /// as `header.stamp` instead.
    ///
    /// Configure subscriber options such as QoS, locality, or transient-local
    /// replay before calling `cache`, because this method switches from the
    /// subscriber builder to a cache builder.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let cache = node
    ///     .subscriber::<String>("/chatter")
    ///     .qos(qos)
    ///     .cache(200)
    ///     .build()
    ///     .await?;
    /// ```
    pub fn cache(self, capacity: usize) -> CacheBuilder<T, S> {
        CacheBuilder::new(self, capacity)
    }
}

impl<T, S> CacheBuilder<T, S, SourceStamp> {
    pub(crate) fn new(sub_builder: SubscriberBuilder<T, S>, capacity: usize) -> Self {
        Self {
            sub_builder,
            capacity,
            stamp: SourceStamp,
        }
    }

    /// Switch to application-level timestamp extraction.
    ///
    /// The extractor receives a reference to the deserialized message and
    /// returns a `Time` representing its logical timestamp (e.g.
    /// `header.stamp`).
    pub fn with_stamp<F, O>(self, extractor: F) -> CacheBuilder<T, S, ExtractorStamp<T, F, O>>
    where
        F: Fn(&T) -> O + Send + Sync + 'static,
        O: Into<Time> + 'static,
    {
        CacheBuilder {
            sub_builder: self.sub_builder,
            capacity: self.capacity,
            stamp: ExtractorStamp(extractor, PhantomData),
        }
    }

    /// Maximum number of messages to retain. Oldest are evicted when full.
    /// A capacity of `0` disables retention and stores no messages.
    pub fn with_capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity;
        self
    }
}

impl<T, S> CacheBuilder<T, S, SourceStamp>
where
    T: Send + Sync + 'static,
    S: for<'a> WireDecoder<Input<'a> = &'a [u8], Output = T> + 'static,
{
    pub async fn build(self) -> Result<Cache<T>> {
        build_cache(self.sub_builder, self.capacity, |received| {
            received.source_time
        })
        .await
    }
}

impl<T, S, F, O> CacheBuilder<T, S, ExtractorStamp<T, F, O>>
where
    F: Fn(&T) -> O + Send + Sync + 'static,
    O: Into<Time> + 'static,
{
    /// Maximum number of messages to retain. Oldest are evicted when full.
    /// A capacity of `0` disables retention and stores no messages.
    pub fn with_capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity;
        self
    }
}

impl<T, S, F, O> CacheBuilder<T, S, ExtractorStamp<T, F, O>>
where
    T: Send + Sync + 'static,
    S: for<'a> WireDecoder<Input<'a> = &'a [u8], Output = T> + 'static,
    F: Fn(&T) -> O + Send + Sync + 'static,
    O: Into<Time> + 'static,
{
    pub async fn build(self) -> Result<Cache<T>> {
        let ExtractorStamp(extractor, _) = self.stamp;
        build_cache(self.sub_builder, self.capacity, move |received| {
            extractor(received.message()).into()
        })
        .await
    }
}

async fn build_cache<T, S>(
    sub_builder: SubscriberBuilder<T, S>,
    capacity: usize,
    stamp: impl Fn(&Received<T>) -> Time + Send + 'static,
) -> Result<Cache<T>>
where
    T: Send + Sync + 'static,
    S: for<'a> WireDecoder<Input<'a> = &'a [u8], Output = T> + 'static,
{
    let mut subscriber = sub_builder.raw().build().await?;
    let inner = Arc::new(RwLock::new(CacheInner::<T>::new(capacity)));
    let task_inner = inner.clone();
    let task = tokio::spawn(async move {
        loop {
            let sample = match subscriber.recv().await {
                Ok(sample) => sample,
                Err(error) => {
                    error!("[CACHE] Failed to receive raw sample: {}", error);
                    break;
                }
            };
            let received = match Received::decode_sample::<S>(&sample) {
                Ok(received) => received,
                Err(error) => {
                    error!(key_expr = %sample.key_expr(), ?error, "[CACHE] Dropping invalid ROS-Z sample");
                    continue;
                }
            };
            let stamp = stamp(&received);
            task_inner.write().insert(stamp, received.into_message());
        }
    });

    debug!("[CACHE] Cache ready");
    Ok(Cache {
        inner,
        _raw_subscriber_task: task,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_inner_capacity_zero_retains_no_messages() {
        let mut inner = CacheInner::new(0);
        inner.insert(Time::from_nanos(1), "first");
        inner.insert(Time::from_nanos(2), "second");

        assert_eq!(inner.len(), 0);
        assert!(inner.is_empty());
    }

    #[test]
    fn cache_inner_capacity_one_keeps_newest_stamp_not_latest_arrival() {
        let mut inner = CacheInner::new(1);
        let newest = Time::from_nanos(2);
        inner.insert(newest, "newer");
        inner.insert(Time::from_nanos(1), "older");

        let (stamp, message) = inner.get_latest_with_stamp().unwrap();
        assert_eq!(stamp, newest);
        assert_eq!(*message, "newer");
        assert_eq!(inner.len(), 1);
    }

    #[test]
    fn cache_inner_preserves_duplicate_timestamps() {
        let mut inner = CacheInner::new(10);
        let stamp = Time::from_nanos(1_000);
        inner.insert(stamp, "first");
        inner.insert(stamp, "second");

        assert_eq!(inner.len(), 2);
        let values = inner.get_interval(stamp, stamp);
        assert_eq!(values.len(), 2);
        assert_eq!(*values[0], "first");
        assert_eq!(*values[1], "second");
    }

    #[test]
    fn cache_inner_evicts_oldest_duplicate_samples_first() {
        let mut inner = CacheInner::new(2);
        let first_stamp = Time::from_nanos(1_000);
        let second_stamp = Time::from_nanos(2_000);
        inner.insert(first_stamp, "first");
        inner.insert(first_stamp, "second");
        inner.insert(second_stamp, "third");

        assert_eq!(inner.len(), 2);
        let values = inner.get_interval(first_stamp, second_stamp);
        assert_eq!(values.len(), 2);
        assert_eq!(*values[0], "second");
        assert_eq!(*values[1], "third");
    }

    #[test]
    fn cache_inner_duplicate_query_selection_is_stable() {
        let mut inner = CacheInner::new(10);
        let stamp = Time::from_nanos(1_000);
        let later_stamp = Time::from_nanos(2_000);
        inner.insert(stamp, "first");
        inner.insert(stamp, "second");
        inner.insert(later_stamp, "third");

        assert_eq!(*inner.get_before(stamp).unwrap(), "second");
        assert_eq!(*inner.get_after(stamp).unwrap(), "first");
        assert_eq!(*inner.get_nearest(stamp).unwrap(), "second");
        let (nearest_stamp, nearest_value) = inner.get_nearest_with_stamp(stamp).unwrap();
        assert_eq!(nearest_stamp, stamp);
        assert_eq!(*nearest_value, "second");
        assert_eq!(*inner.get_after(Time::from_nanos(1_500)).unwrap(), "third");
    }

    #[test]
    fn stamped_lookups_keep_the_bracketing_sample_times() {
        let mut inner = CacheInner::new(3);
        let early = Time::from_nanos(10);
        let late = Time::from_nanos(30);
        let query = Time::from_nanos(25);
        inner.insert(early, 1);
        inner.insert(early, 2);
        inner.insert(late, 3);

        assert_eq!(
            inner.get_before_with_stamp(query),
            Some((early, Arc::new(2)))
        );
        assert_eq!(inner.get_after_with_stamp(query), Some((late, Arc::new(3))));
        assert_eq!(
            inner.get_after_with_stamp(early),
            Some((early, Arc::new(1)))
        );
        assert!(inner.get_before_with_stamp(Time::from_nanos(5)).is_none());
        assert!(inner.get_after_with_stamp(Time::from_nanos(40)).is_none());
    }

    #[test]
    fn cache_inner_get_nearest_with_stamp_returns_selected_stamp() {
        let mut inner = CacheInner::new(10);
        let before_stamp = Time::from_nanos(1_000);
        let after_stamp = Time::from_nanos(3_000);
        inner.insert(before_stamp, "before");
        inner.insert(after_stamp, "after");

        let (nearest_stamp, nearest_value) = inner
            .get_nearest_with_stamp(Time::from_nanos(2_500))
            .unwrap();
        assert_eq!(nearest_stamp, after_stamp);
        assert_eq!(*nearest_value, "after");
    }

    #[test]
    fn cache_inner_get_nearest_with_stamp_prefers_earlier_stamp_on_tie() {
        let mut inner = CacheInner::new(10);
        let before_stamp = Time::from_nanos(1_000);
        let after_stamp = Time::from_nanos(3_000);
        inner.insert(before_stamp, "before");
        inner.insert(after_stamp, "after");

        let (nearest_stamp, nearest_value) = inner
            .get_nearest_with_stamp(Time::from_nanos(2_000))
            .unwrap();
        assert_eq!(nearest_stamp, before_stamp);
        assert_eq!(*nearest_value, "before");
    }
}
