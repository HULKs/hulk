use std::{
    any::Any,
    collections::HashMap,
    marker::PhantomData,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use parking_lot::Mutex;
use ros_z::{
    Message,
    qos::{QosDurability, QosProfile},
    time::Time,
};

use super::{
    Connection, PlanObservation, TimeEncoding, TimeProjection, decode_record,
    plan::{
        self, Evaluation, InputSpec, Requirement, Sample, Selection, Source, State, TopicSource,
        Value,
    },
    query_error,
};
use crate::{Result, SampleRecord};

/// A typed source. Relative names are resolved when the query is observed.
pub struct Topic<T> {
    source: TopicSource,
    marker: PhantomData<fn() -> T>,
}

/// Select by source time unless [`Topic::timestamp`] specifies a payload field.
///
/// ```no_run
/// # use ros_z_debug::query::{topic, Connection};
/// # fn example(connection: &Connection) -> ros_z_debug::Result<()> {
/// let mut count = topic::<u64>("count").latest().observe(connection, "/robot")?;
/// if let Some(record) = count.snapshot()? {
///     println!("{}", record.value);
/// }
/// # Ok(()) }
/// ```
pub fn topic<T: Message>(name: &str) -> Topic<T> {
    let mut source = TopicSource::new(name, TimeProjection::SourceTime);
    source.expected_type = Some(T::type_info());
    Topic {
        source,
        marker: PhantomData,
    }
}

type Record<T> = Arc<SampleRecord<T>>;

/// On an exact match both endpoints point to the same record.
pub struct Bracket<T> {
    pub before: Record<T>,
    pub after: Record<T>,
}

impl<T: Message> Topic<T> {
    pub fn timestamp(mut self, path: &str) -> Result<Self> {
        self.source.projection = TimeProjection::field(path, TimeEncoding::RosZTime)?;
        Ok(self)
    }

    /// Request transient-local durability for live subscriptions.
    pub fn latched(mut self) -> Self {
        self.source.live_policy = self.source.live_policy.with_subscriber_qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        });
        self
    }

    pub fn source(&self) -> Source {
        self.source.clone().into()
    }

    fn select<R>(&self, selection: Selection, decode: Decode<R>) -> Selector<R> {
        Selector {
            spec: InputSpec {
                source: self.source(),
                selection,
            },
            decode,
        }
    }

    /// Latest sample at or before the reference time.
    pub fn latest(&self) -> Selector<Option<Record<T>>> {
        self.select(Selection::latest(), single::<T>)
    }

    pub fn exact(&self) -> Selector<Option<Record<T>>> {
        self.select(Selection::Exact, single::<T>)
    }

    /// Closest sample within `max_age` on either side. Ties favor the earlier sample.
    pub fn nearest(&self, max_age: Duration) -> Selector<Option<Record<T>>> {
        self.select(Selection::Nearest { max_age }, single::<T>)
    }

    /// Strictly earlier than the reference time.
    pub fn before(&self, max_age: Duration) -> Selector<Option<Record<T>>> {
        self.select(Selection::BeforeWithin { max_age }, single::<T>)
    }

    /// Strictly later than the reference time.
    pub fn after(&self, max_age: Duration) -> Selector<Option<Record<T>>> {
        self.select(Selection::AfterWithin { max_age }, single::<T>)
    }

    /// An exact match or two surrounding samples at most `max_gap` apart.
    /// An exact match shares one record between both endpoints.
    pub fn bracket(&self, max_gap: Duration) -> Selector<Option<Bracket<T>>> {
        self.select(
            Selection::Bracket { max_gap },
            |samples, cache| match samples {
                [] => Ok(None),
                [sample] => {
                    let before = cache.decode::<T>(sample)?;
                    Ok(Some(Bracket {
                        after: before.clone(),
                        before,
                    }))
                }
                [before, after] => Ok(Some(Bracket {
                    before: cache.decode(before)?,
                    after: cache.decode(after)?,
                })),
                _ => Err(query_error("expected at most two bracket endpoints")),
            },
        )
    }

    /// Trailing window ending at the reference time, inclusive.
    pub fn window(&self, duration: Duration) -> Selector<Vec<Record<T>>> {
        self.around(duration, Duration::ZERO)
    }

    pub fn around(&self, before: Duration, after: Duration) -> Selector<Vec<Record<T>>> {
        self.select(Selection::Window { before, after }, |samples, cache| {
            samples.iter().map(|sample| cache.decode(sample)).collect()
        })
    }
}

fn single<T: Message>(samples: &[Sample], cache: &mut Cache) -> Result<Option<Record<T>>> {
    match samples {
        [] => Ok(None),
        [sample] => cache.decode(sample).map(Some),
        _ => Err(query_error("expected at most one sample")),
    }
}

type Decode<R> = fn(&[Sample], &mut Cache) -> Result<R>;

/// A selection relative to a frame's primary time or the standalone cursor.
pub struct Selector<R> {
    spec: InputSpec,
    decode: Decode<R>,
}

impl<R> Selector<R> {
    pub fn observe(
        self,
        connection: &Connection,
        namespace: &str,
    ) -> Result<SelectionObservation<R>> {
        let mut plan = plan::select(self.spec.source, self.spec.selection);
        plan.resolve_topics(namespace)?;
        Ok(SelectionObservation {
            raw: connection
                .backend
                .observe(connection.cursor.clone(), plan)?,
            decode: self.decode,
            cache: Cache::default(),
        })
    }
}

pub struct SelectionObservation<R> {
    raw: PlanObservation,
    decode: Decode<R>,
    cache: Cache,
}

impl<R> SelectionObservation<R> {
    pub fn raw(&self) -> &PlanObservation {
        &self.raw
    }

    /// Pending selections and results from before a seek return an empty result.
    /// Forward playback preserves the cursor revision, so the latest reply may
    /// lag behind the cursor even outside its `valid_for` range.
    pub fn snapshot(&mut self) -> Result<R> {
        let status = self.raw.status();
        let samples = match &status.snapshot.evaluation.state {
            _ if !status.current => &[][..],
            State::Pending => &[],
            State::Failed(error) => return Err(query_error(error)),
            State::Ready(Value::Records(samples)) => samples,
            State::Ready(_) => return Err(query_error("expected a record selection")),
        };
        self.cache.read(samples, self.decode)
    }
}

/// A typed slot belonging to exactly one [`FrameQuery`].
pub struct Input<R> {
    query: u64,
    slot: usize,
    decode: Decode<R>,
}

impl<R> Copy for Input<R> {}
impl<R> Clone for Input<R> {
    fn clone(&self) -> Self {
        *self
    }
}

/// Build a query with an ordered list of raw or typed primary sources.
/// The default live lookback is 200 ms.
///
/// ```no_run
/// # use ros_z_debug::query::{frame, topic, Connection};
/// # fn example(connection: &Connection) -> ros_z_debug::Result<()> {
/// let mut query = frame(topic::<u64>("ticks").source());
/// let count = query.include(topic::<u64>("count").latest());
/// let mut observation = query.observe(connection, "/robot")?;
/// if let Some(frame) = observation.snapshot()? {
///     if let Some(sample) = frame.get(count)? {
///         println!("{:?}: {}", frame.time(), sample.value);
///     }
/// }
/// # Ok(()) }
/// ```
pub fn frame(primary: Source) -> FrameQuery {
    FrameQuery::new(vec![primary])
}

pub struct FrameQuery {
    id: u64,
    primaries: Vec<Source>,
    inputs: Vec<(Requirement, InputSpec)>,
    fallback_to_inputs: bool,
    max_lag: Duration,
}

impl FrameQuery {
    fn new(primaries: Vec<Source>) -> Self {
        static NEXT_QUERY: AtomicU64 = AtomicU64::new(0);
        Self {
            id: NEXT_QUERY.fetch_add(1, Ordering::Relaxed),
            fallback_to_inputs: primaries.is_empty(),
            primaries,
            inputs: vec![],
            max_lag: Duration::from_millis(200),
        }
    }

    /// Anchor the frame at the newest eligible sample across attached sources
    /// at or before the cursor, without giving earlier inputs priority.
    /// Attach at least one input before calling [`Self::observe`].
    pub fn from_inputs() -> Self {
        Self::new(vec![])
    }

    /// Append a lower-priority primary. Replay uses the first eligible source.
    /// Live prefers the first fresh source, then the newest eligible stale sample.
    pub fn fallback(mut self, source: Source) -> Self {
        self.primaries.push(source);
        self
    }

    /// When replay has no eligible primary, use the newest eligible input.
    /// If no live primary is fresh within [`Self::max_lag`], choose the newest
    /// eligible sample across stale primaries and attached inputs.
    pub fn fallback_to_inputs(mut self) -> Self {
        self.fallback_to_inputs = true;
        self
    }

    /// Set the live lookback for preferred matches and primary freshness.
    /// A stalled source can still supply its newest sample. Replay ignores this limit.
    pub fn max_lag(mut self, duration: Duration) -> Self {
        self.max_lag = duration;
        self
    }

    fn add<R>(&mut self, requirement: Requirement, selector: Selector<R>) -> Input<R> {
        let slot = self.inputs.len();
        self.inputs.push((requirement, selector.spec));
        Input {
            query: self.id,
            slot,
            decode: selector.decode,
        }
    }

    /// Reject primary candidates without this input.
    pub fn require<R>(&mut self, selector: Selector<R>) -> Input<R> {
        self.add(Requirement::Require, selector)
    }

    /// Favor live candidates matching this input.
    pub fn prefer<R>(&mut self, selector: Selector<R>) -> Input<R> {
        self.add(Requirement::Prefer, selector)
    }

    /// Attach this input without scoring primary candidates. Its source can
    /// supply a fallback only when [`Self::fallback_to_inputs`] is enabled.
    pub fn include<R>(&mut self, selector: Selector<R>) -> Input<R> {
        self.add(Requirement::Include, selector)
    }

    pub fn observe(self, connection: &Connection, namespace: &str) -> Result<FrameObservation> {
        let slots = self.inputs.len();
        let mut plan = plan::frame(self.primaries, self.inputs, self.max_lag);
        if self.fallback_to_inputs {
            plan = plan.fallback_to_inputs();
        }
        plan.resolve_topics(namespace)?;
        let raw = connection
            .backend
            .observe(connection.cursor.clone(), plan)?;
        Ok(FrameObservation {
            raw,
            query: self.id,
            caches: (0..slots).map(|_| Mutex::default()).collect(),
            last: None,
        })
    }
}

pub struct FrameObservation {
    raw: PlanObservation,
    query: u64,
    caches: Arc<[Mutex<Cache>]>,
    last: Option<Frame>,
}

impl FrameObservation {
    pub fn raw(&self) -> &PlanObservation {
        &self.raw
    }

    /// `None` means pending or invalidated by a seek or rewind. A settled
    /// empty answer has no primary.
    ///
    /// Continuous forward playback deliberately keeps in-flight replies usable.
    /// [`CursorHandle::advance`](super::CursorHandle::advance) preserves the
    /// revision, so the frame may lag behind the cursor even outside `valid_for`.
    /// An explicit seek with [`CursorHandle::set`](super::CursorHandle::set)
    /// to a different position invalidates those replies immediately.
    pub fn snapshot(&mut self) -> Result<Option<Frame>> {
        let status = self.raw.status();
        if !status.current {
            return Ok(None);
        }
        let evaluation = &status.snapshot.evaluation;
        if let Some(last) = &self.last
            && Arc::ptr_eq(&last.evaluation, evaluation)
        {
            return Ok(Some(last.clone()));
        }
        let inputs = match &evaluation.state {
            State::Pending => return Ok(None),
            State::Failed(error) => return Err(query_error(error)),
            State::Ready(Value::Frames(frames)) => match frames.as_slice() {
                [] => &[][..],
                [frame] if frame.inputs.len() == self.caches.len() => &frame.inputs[..],
                [_] => return Err(query_error("unexpected frame input count")),
                _ => return Err(query_error("expected at most one frame")),
            },
            State::Ready(_) => return Err(query_error("expected a frame result")),
        };
        let mut diagnostics = Vec::new();
        for dependency in &evaluation.dependencies {
            let topic = &dependency.source.topic;
            if let State::Failed(error) = &dependency.resolution {
                diagnostics.push(format!("{topic}: {error}"));
            }
            if dependency
                .coverage
                .is_some_and(|coverage| coverage.truncated)
            {
                diagnostics.push(format!(
                    "{topic}: selection truncated; history may be incomplete"
                ));
            }
            for message in &dependency.diagnostics {
                diagnostics.push(format!("{topic}: {message}"));
            }
        }
        for (slot, state) in inputs.iter().enumerate() {
            if let State::Failed(error) = state {
                diagnostics.push(format!("input {slot}: {error}"));
            }
        }
        let frame = Frame {
            evaluation: evaluation.clone(),
            query: self.query,
            caches: self.caches.clone(),
            diagnostics: diagnostics.into(),
        };
        self.last = Some(frame.clone());
        Ok(Some(frame))
    }
}

/// Owned immutable selection. Clones share raw metadata and decoded records.
#[derive(Clone)]
pub struct Frame {
    evaluation: Arc<Evaluation>,
    query: u64,
    caches: Arc<[Mutex<Cache>]>,
    diagnostics: Arc<[String]>,
}

impl Frame {
    fn selected(&self) -> Option<&plan::Frame> {
        match &self.evaluation.state {
            State::Ready(Value::Frames(frames)) => frames.first(),
            _ => None,
        }
    }

    pub fn primary(&self) -> Option<&Sample> {
        self.selected().map(|frame| &frame.primary)
    }

    pub fn time(&self) -> Option<Time> {
        self.primary().map(|sample| sample.record.time)
    }

    /// Whether this evaluation covers `time` while the source views stay unchanged.
    /// During forward playback a current frame can lag behind the cursor.
    pub fn valid_for(&self, time: Time) -> bool {
        self.evaluation.valid_for.contains(time)
    }

    /// Source and input failures, truncated selections, and backend diagnostics.
    pub fn diagnostics(&self) -> &[String] {
        &self.diagnostics
    }

    pub fn is_pending(&self) -> bool {
        !self.evaluation.settled()
            || self.selected().is_some_and(|frame| {
                frame
                    .inputs
                    .iter()
                    .any(|state| matches!(state, State::Pending))
            })
    }

    /// Missing and pending slots yield empty selections. Failed slots return errors.
    pub fn get<R>(&self, input: Input<R>) -> Result<R> {
        if self.query != input.query {
            return Err(query_error("input belongs to a different frame query"));
        }
        let samples = match self.selected().map(|frame| &frame.inputs[input.slot]) {
            None | Some(State::Pending) => &[][..],
            Some(State::Failed(error)) => {
                return Err(query_error(format!("input {}: {error}", input.slot)));
            }
            Some(State::Ready(samples)) => samples.as_slice(),
        };
        self.caches[input.slot].lock().read(samples, input.decode)
    }

    /// Compare the primary and every input, independently of diagnostics.
    pub fn same_data(&self, other: &Self) -> bool {
        if self.query != other.query {
            return false;
        }
        if Arc::ptr_eq(&self.evaluation, &other.evaluation) {
            return true;
        }
        match (self.selected(), other.selected()) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                same_sample(&a.primary, &b.primary)
                    && a.inputs.iter().zip(&b.inputs).all(|pair| match pair {
                        (State::Pending, State::Pending) => true,
                        (State::Failed(a), State::Failed(b)) => a == b,
                        (State::Ready(a), State::Ready(b)) => {
                            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_sample(a, b))
                        }
                        _ => false,
                    })
            }
            _ => false,
        }
    }
}

type Key = (u64, Option<([u8; 16], i64)>, Time);

fn key(sample: &Sample) -> Key {
    let record = &sample.record;
    (record.id, record.publication, record.time)
}

fn same_sample(a: &Sample, b: &Sample) -> bool {
    key(a) == key(b) && a.topic.name == b.topic.name && a.topic.type_info == b.topic.type_info
}

// Each slot has a fixed topic and message type. Keep only the last read selection.
#[derive(Default)]
struct Cache {
    records: HashMap<Key, std::result::Result<Arc<dyn Any + Send + Sync>, String>>,
}

impl Cache {
    fn read<R>(&mut self, samples: &[Sample], decode: Decode<R>) -> Result<R> {
        if self.records.len() != samples.len()
            || samples.iter().any(|s| !self.records.contains_key(&key(s)))
        {
            self.records = samples
                .iter()
                .filter_map(|s| {
                    let key = key(s);
                    self.records.remove(&key).map(|record| (key, record))
                })
                .collect();
        }
        decode(samples, self)
    }

    fn decode<T: Message>(&mut self, sample: &Sample) -> Result<Record<T>> {
        let result = self.records.entry(key(sample)).or_insert_with(|| {
            decode_record::<T>(&sample.record, &sample.topic)
                .map(|record| record as Arc<dyn Any + Send + Sync>)
                .map_err(|error| format!("{}: {error}", sample.topic.name))
        });
        result
            .as_ref()
            .map_err(query_error)?
            .clone()
            .downcast()
            .map_err(|_| query_error("unexpected decoded record type"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{
        Backend, Coverage, Cursor, CursorHandle, PlanSnapshot, RawRecord, SourceCoverage,
        TopicInfo, TopicList,
        plan::{QueryPlan, SourceState, SourceView, TimeIndex},
    };
    use ros_z::message::WireEncoder;
    use tokio::sync::watch;

    struct Timeline(usize);

    impl TimeIndex for Timeline {
        fn len(&self) -> usize {
            self.0
        }
        fn time(&self, index: usize) -> Time {
            Time::from_nanos([10, 20, 30][index])
        }
    }

    impl Backend for Timeline {
        fn topics(&self) -> TopicList {
            TopicList::new(watch::channel(Default::default()).1)
        }

        fn observe(&self, cursor: CursorHandle, plan: QueryPlan) -> Result<PlanObservation> {
            let sources = plan.sources()?;
            let views: Vec<_> = sources
                .iter()
                .map(|source| {
                    assert!(source.topic.starts_with("/robot/"));
                    assert_eq!(source.expected_type, Some(u64::type_info()));
                    match source.topic.as_str() {
                        "/robot/missing" => return SourceState::Absent,
                        "/robot/loading" => return SourceState::Pending,
                        "/robot/broken" => return SourceState::Failed("invalid timestamp".into()),
                        _ => {}
                    }
                    SourceState::Ready(SourceView {
                        topic: TopicInfo {
                            name: source.topic.clone(),
                            type_info: u64::type_info(),
                            schema: None,
                            error: None,
                        },
                        index: Arc::new(Timeline(if source.topic == "/robot/older" {
                            1
                        } else {
                            self.0
                        })),
                        coverage: Coverage {
                            source: SourceCoverage::Complete,
                            truncated: false,
                        },
                        diagnostics: vec![],
                    })
                })
                .collect();
            let plan = if sources
                .iter()
                .any(|source| source.topic == "/robot/odometry")
            {
                plan.with_max_rows(std::num::NonZeroUsize::new(2).unwrap())
            } else {
                plan
            };
            let revision = cursor.position().revision;
            Ok(PlanObservation::new(
                cursor.clone(),
                move || {
                    let Cursor::At(time) = cursor.position().cursor else {
                        panic!("expected replay")
                    };
                    let evaluation = plan
                        .evaluate(time, &views, |source, slot| {
                            let SourceState::Ready(view) = &views[source] else {
                                panic!("expected ready source")
                            };
                            let id = slot as u64;
                            Ok(Arc::new(RawRecord {
                                id,
                                publication: None,
                                time: view.index.time(slot),
                                source_time: view.index.time(slot),
                                log_time: None,
                                data: <u64 as Message>::Codec::serialize(&id).unwrap().into(),
                            }))
                        })
                        .unwrap();
                    Arc::new(PlanSnapshot {
                        revision,
                        evaluation: Arc::new(evaluation),
                    })
                },
                watch::channel(0).1,
            ))
        }
    }

    fn connection(time: i64) -> Connection {
        Connection {
            backend: Arc::new(Timeline(3)),
            cursor: CursorHandle::new(Cursor::At(Time::from_nanos(time))),
        }
    }

    fn fixed_reply(cursor: &CursorHandle, reply: Arc<PlanSnapshot>) -> PlanObservation {
        PlanObservation::new(cursor.clone(), move || reply.clone(), watch::channel(0).1)
    }

    #[test]
    fn forward_playback_accepts_lagging_replies_until_a_seek() -> Result<()> {
        let connection = connection(10);
        let count = topic::<u64>("count");
        let mut frames = frame(count.source()).observe(&connection, "/robot")?;
        let mut latest = count.latest().observe(&connection, "/robot")?;
        let cursor = &connection.cursor;
        frames.raw = fixed_reply(cursor, frames.raw().snapshot());
        latest.raw = fixed_reply(cursor, latest.raw().snapshot());

        let target = Time::from_nanos(30);
        cursor.advance(target);
        for raw in [frames.raw(), latest.raw()] {
            assert!(!raw.snapshot().evaluation.valid_for.contains(target));
            assert!(raw.status().current);
        }
        let frame = frames.snapshot()?.unwrap();
        assert_eq!(frame.time(), Some(Time::from_nanos(10)));
        assert!(frame.valid_for(Time::from_nanos(10)));
        assert!(!frame.valid_for(target));
        assert_eq!(latest.snapshot()?.unwrap().value, 0);

        cursor.set(Cursor::At(Time::from_nanos(31)));
        assert!(frames.snapshot()?.is_none());
        assert!(latest.snapshot()?.is_none());
        Ok(())
    }

    #[test]
    fn single_rejects_extra_rows_and_caches_failures_by_publication() -> Result<()> {
        let connection = connection(10);
        let mut latest = topic::<u64>("count")
            .latest()
            .observe(&connection, "/robot")?;
        let reply = latest.raw().snapshot();
        let State::Ready(Value::Records(samples)) = &reply.evaluation.state else {
            panic!("expected a selection")
        };
        let mut read = |rows| {
            let evaluation = Evaluation {
                state: State::Ready(Value::Records(rows)),
                ..(*reply.evaluation).clone()
            };
            latest.raw = fixed_reply(
                &connection.cursor,
                Arc::new(PlanSnapshot {
                    revision: reply.revision,
                    evaluation: Arc::new(evaluation),
                }),
            );
            latest.snapshot()
        };
        let valid = samples[0].clone();
        assert!(read(vec![valid.clone(), valid.clone()]).is_err());

        let mut corrupt = valid.clone();
        Arc::make_mut(&mut corrupt.record).data = Arc::from([]);
        assert!(read(vec![corrupt]).is_err());
        // Change bytes under the same identity to detect a second decode.
        assert!(read(vec![valid.clone()]).is_err());
        let mut replacement = valid;
        Arc::make_mut(&mut replacement.record).publication = Some(([1; 16], 1));
        assert_eq!(read(vec![replacement])?.unwrap().value, 0);
        Ok(())
    }

    #[test]
    fn standalone_selections_use_the_cursor() -> Result<()> {
        let connection = connection(15);
        let count = topic::<u64>("count");
        let age = Duration::from_nanos(5);
        let read = |selector: Selector<Option<Record<u64>>>| -> Result<_> {
            Ok(selector
                .observe(&connection, "/robot")?
                .snapshot()?
                .map(|r| r.value))
        };
        assert_eq!(read(count.exact())?, None);
        assert_eq!(read(count.nearest(age))?, Some(0));
        assert_eq!(read(count.before(age))?, Some(0));
        assert_eq!(read(count.after(age))?, Some(1));
        assert_eq!(read(count.after(Duration::from_nanos(4)))?, None);
        let mut window = count.around(age, age).observe(&connection, "/robot")?;
        let records = window.snapshot()?;
        assert_eq!(records.len(), 2);
        connection.cursor.advance(Time::from_nanos(20));
        assert!(Arc::ptr_eq(&records[1], &window.snapshot()?[0]));
        assert_eq!(read(count.exact())?, Some(1));
        Ok(())
    }

    #[test]
    fn input_only_frame_uses_newest_source_at_replay_cursor() -> Result<()> {
        let connection = connection(25);
        let mut query = FrameQuery::from_inputs();
        let older = query.include(topic::<u64>("older").latest());
        let newer = query.include(topic::<u64>("newer").latest());
        let mut observation = query.observe(&connection, "/robot")?;
        let frame = observation.snapshot()?.unwrap();
        assert_eq!(frame.time(), Some(Time::from_nanos(20)));
        assert_eq!(frame.primary().unwrap().topic.name, "/robot/newer");
        assert_eq!(frame.get(older)?.unwrap().value, 0);
        assert_eq!(frame.get(newer)?.unwrap().value, 1);
        Ok(())
    }

    #[test]
    fn missing_primary_falls_back_to_input_and_reports_truncated_history() -> Result<()> {
        let connection = connection(25);
        let mut query = frame(topic::<u64>("missing").source()).fallback_to_inputs();
        let trail = query.include(topic::<u64>("odometry").window(Duration::from_nanos(10)));
        let mut observation = query.observe(&connection, "/robot")?;
        let frame = observation.snapshot()?.unwrap();
        assert_eq!(frame.time(), Some(Time::from_nanos(20)));
        assert_eq!(frame.get(trail)?.len(), 1);
        assert!(frame.diagnostics().iter().any(|message|
            message.contains("/robot/odometry") && message.contains("truncated")
        ));
        Ok(())
    }

    #[test]
    fn empty_frame_is_distinct_from_partial_frame() -> Result<()> {
        let connection = connection(0);
        let mut query = frame(topic::<u64>("ticks").source());
        let loading = query.include(topic::<u64>("loading").latest());
        let broken = query.include(topic::<u64>("broken").latest());
        let mut observation = query.observe(&connection, "/robot")?;
        let empty = observation.snapshot()?.unwrap();
        assert!(empty.primary().is_none());
        assert!(empty.get(loading)?.is_none());
        connection.cursor.advance(Time::from_nanos(10));
        let partial = observation.snapshot()?.unwrap();
        assert!(partial.is_pending());
        assert!(partial.get(loading)?.is_none());
        assert!(partial.get(broken).is_err());
        assert!(
            partial
                .diagnostics()
                .iter()
                .any(|d| d.contains("/robot/broken"))
        );
        Ok(())
    }

    #[test]
    fn frame_inputs_follow_primary_and_reject_foreign_handles() -> Result<()> {
        let connection = connection(25);
        let count = topic::<u64>("count");
        let mut query = frame(count.source());
        let exact = query.require(count.exact());
        let bracket = query.prefer(count.bracket(Duration::from_nanos(10)));
        let history = query.include(count.window(Duration::from_nanos(10)));
        let foreign = frame(count.source()).require(count.exact());
        let mut observation = query.observe(&connection, "/robot")?;
        let first = observation.snapshot()?.unwrap();
        assert_eq!(first.time(), Some(Time::from_nanos(20)));
        assert!(first.get(foreign).is_err());
        let endpoints = first.get(bracket)?.unwrap();
        assert!(Arc::ptr_eq(&endpoints.before, &endpoints.after));
        let again = observation.snapshot()?.unwrap();
        assert!(first.same_data(&again));
        assert!(Arc::ptr_eq(
            &first.get(exact)?.unwrap(),
            &again.get(exact)?.unwrap()
        ));
        let records = first.get(history)?;
        connection.cursor.advance(Time::from_nanos(30));
        let next = observation.snapshot()?.unwrap();
        assert!(!first.same_data(&next));
        assert!(Arc::ptr_eq(&records[1], &next.get(history)?[0]));
        connection.cursor.set(Cursor::At(Time::zero()));
        assert!(observation.snapshot()?.is_none());
        Ok(())
    }
}
