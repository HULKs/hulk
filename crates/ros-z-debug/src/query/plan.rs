//! Serializable, bounded queries over timestamped sources. Storage and payload
//! decoding are deliberately outside the evaluator.
use std::{
    collections::{BTreeSet, HashMap},
    num::NonZeroUsize,
    sync::Arc,
    time::Duration,
};

use ros_z::{TypeInfo, time::Time};
use serde::{Deserialize, Serialize};

use super::{
    Coverage, CursorRange, MAX_PAYLOAD_BYTES, MAX_ROWS, MissingMatches, RawRecord, TimeProjection,
    TopicInfo, TopicSnapshot, query_error,
};
use crate::{ObservationPolicy, Result, TargetIdentity, TopicReference};

const MAX_NODES: usize = 128;
const MAX_CANDIDATES: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicSource {
    pub topic: String,
    pub projection: TimeProjection,
    /// Reject incompatible schemas before selecting records or extracting timestamps.
    pub expected_type: Option<TypeInfo>,
    #[serde(default)]
    pub live_policy: ObservationPolicy,
}

impl TopicSource {
    pub fn new(topic: impl Into<String>, projection: TimeProjection) -> Self {
        Self {
            topic: topic.into(),
            projection,
            expected_type: None,
            live_policy: Default::default(),
        }
    }

    fn accepts(&self, topic: &TopicInfo) -> bool {
        self.topic == topic.name
            && self
                .expected_type
                .as_ref()
                .is_none_or(|expected| expected == &topic.type_info)
    }
}

/// Source fallback depends on presence, never on payload or query success.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source(Vec<TopicSource>);

impl From<TopicSource> for Source {
    fn from(source: TopicSource) -> Self {
        Self(vec![source])
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
/// Temporal selections return records in chronological `(time, id)` order.
pub enum Selection {
    /// Up to `count` latest records at or before the timestamp.
    AtOrBefore { count: NonZeroUsize },
    /// Up to `count` earliest records strictly after the timestamp.
    After { count: NonZeroUsize },
    /// At most one matching record; duplicate timestamps prefer the latest ID.
    Exact,
    /// One exact match or two surrounding endpoints, at most `max_gap` apart.
    Bracket { max_gap: Duration },
    /// All records in the inclusive interval `[at - before, at + after]`.
    Window { before: Duration, after: Duration },
    /// Closest record within `max_age`; ties favor the earlier timestamp.
    Nearest { max_age: Duration },
    /// Latest record strictly before the timestamp, within `max_age`.
    BeforeWithin { max_age: Duration },
    /// Earliest record strictly after the timestamp, within `max_age`.
    AfterWithin { max_age: Duration },
}

impl Selection {
    fn is_history(&self) -> bool {
        match self {
            Self::Window { .. } => true,
            Self::AtOrBefore { count } | Self::After { count } => count.get() > 1,
            _ => false,
        }
    }

    pub fn latest() -> Self {
        Self::AtOrBefore {
            count: NonZeroUsize::MIN,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSpec {
    pub source: Source,
    pub selection: Selection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Requirement {
    /// Reject primaries without a match.
    Require,
    /// Favor live primaries matching more distinct preferred inputs.
    Prefer,
    /// Attach matches without affecting primary selection.
    Include,
}

/// Choose one frame from ordered primary sources. Replay takes the newest
/// eligible record at or before the cursor. Live scores within `max_lag`,
/// breaking ties by newest timestamp and ID.
pub fn frame(
    primaries: Vec<Source>,
    inputs: Vec<(Requirement, InputSpec)>,
    max_lag: Duration,
) -> QueryPlan {
    QueryPlan::new(Query::Frame {
        primaries,
        inputs,
        max_lag,
        fallback_to_inputs: false,
    })
}

/// Select records relative to the cursor.
pub fn select(source: Source, selection: Selection) -> QueryPlan {
    QueryPlan::new(Query::Select(InputSpec { source, selection }))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Query {
    Select(InputSpec),
    Frame {
        primaries: Vec<Source>,
        inputs: Vec<(Requirement, InputSpec)>,
        max_lag: Duration,
        fallback_to_inputs: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueryPlan {
    query: Query,
    max_rows: NonZeroUsize,
}

impl Source {
    fn matches_catalog(&self, topic: &TopicInfo, catalog: &[TopicInfo]) -> bool {
        self.0
            .iter()
            .find(|source| catalog.iter().any(|entry| entry.name == source.topic))
            .is_some_and(|source| source.accepts(topic))
    }

    pub fn first_present(sources: impl IntoIterator<Item = TopicSource>) -> Self {
        Self(sources.into_iter().collect())
    }

    fn alternatives(&self) -> Result<&[TopicSource]> {
        if self.0.is_empty() || self.0.len() > 32 {
            return Err(query_error("invalid source alternatives"));
        }
        Ok(&self.0)
    }

    /// Resolve every alternative against the selected target before submission.
    pub fn resolve_topics(&mut self, target: &TargetIdentity) -> Result<()> {
        let topics = self
            .alternatives()?
            .iter()
            .map(|source| TopicReference::new(&source.topic)?.resolve(target))
            .collect::<Result<Vec<_>>>()?;
        for (source, topic) in self.0.iter_mut().zip(topics) {
            source.topic = topic;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State<T> {
    Pending,
    Ready(T),
    Failed(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sample {
    pub topic: TopicInfo,
    pub record: Arc<RawRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame<R = Sample> {
    pub primary: R,
    pub inputs: Vec<State<Vec<R>>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Value<R = Sample> {
    Records(Vec<R>),
    Frames(Vec<Frame<R>>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Dependency {
    pub source: TopicSource,
    pub resolution: State<()>,
    pub coverage: Option<Coverage>,
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Evaluation<R = Sample> {
    pub cursor: Time,
    pub valid_for: CursorRange,
    pub bounds: Option<(Time, Time)>,
    /// First rejected candidate of a required-input selection, in evaluation order.
    pub missing: Option<MissingMatches>,
    pub state: State<Value<R>>,
    pub dependencies: Vec<Dependency>,
}

impl<R> Evaluation<R> {
    pub(super) fn try_map_samples<T>(
        self,
        mut map: impl FnMut(R) -> Result<T>,
    ) -> Result<Evaluation<T>> {
        // Malformed wire samples must reject the whole reply, including optional inputs.
        let mut error = None;
        let state = map_state(self.state, &mut |record| {
            map(record).map_err(|cause| {
                let message = cause.to_string();
                error = Some(cause);
                query_error(message)
            })
        });
        if let Some(error) = error {
            return Err(error);
        }
        Ok(Evaluation {
            cursor: self.cursor,
            valid_for: self.valid_for,
            bounds: self.bounds,
            missing: self.missing,
            state,
            dependencies: self.dependencies,
        })
    }

    pub(super) fn unresolved(cursor: Time, state: State<Value<R>>) -> Self {
        Self {
            cursor,
            valid_for: CursorRange {
                start: cursor,
                end: None,
            },
            bounds: None,
            missing: None,
            state,
            dependencies: vec![],
        }
    }

    pub fn settled(&self) -> bool {
        self.dependencies
            .iter()
            .all(|d| d.resolution != State::Pending)
    }
}

/// Immutable Live snapshots and pinned recording indexes, sorted by timestamp.
pub trait TimeIndex {
    fn len(&self) -> usize;
    fn time(&self, index: usize) -> Time;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// First index where `predicate` is false; it must be true then false in index order.
    fn partition_point(&self, predicate: &dyn Fn(Time) -> bool) -> usize {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if predicate(self.time(mid)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

pub struct SourceView {
    pub topic: TopicInfo,
    pub index: Arc<dyn TimeIndex + Send + Sync>,
    pub coverage: Coverage,
    pub diagnostics: Vec<String>,
}

/// Absent is known catalog absence, distinct from an unresolved source.
pub enum SourceState {
    Absent,
    Pending,
    Failed(String),
    Ready(SourceView),
}

#[derive(Clone, Copy)]
struct Reference {
    source: usize,
    slot: usize,
    time: Time,
}

pub type LoadedRecord = std::result::Result<Arc<RawRecord>, String>;

impl QueryPlan {
    fn new(query: Query) -> Self {
        Self {
            query,
            max_rows: NonZeroUsize::new(MAX_ROWS).expect("nonzero response limit"),
        }
    }

    fn primaries(&self) -> &[Source] {
        match &self.query {
            Query::Select(spec) => std::slice::from_ref(&spec.source),
            Query::Frame { primaries, .. } => primaries,
        }
    }

    fn inputs(&self) -> &[(Requirement, InputSpec)] {
        match &self.query {
            Query::Select(_) => &[],
            Query::Frame { inputs, .. } => inputs,
        }
    }

    fn groups(&self) -> impl Iterator<Item = &Source> {
        self.primaries()
            .iter()
            .chain(self.inputs().iter().map(|(_, input)| &input.source))
    }

    fn candidates(&self) -> impl Iterator<Item = &Source> {
        let fallback = matches!(
            self.query,
            Query::Frame {
                fallback_to_inputs: true,
                ..
            }
        );
        let extra = if fallback { self.inputs().len() } else { 0 };
        self.groups().take(self.primaries().len() + extra)
    }

    /// With no usable primary (or only stalled live primaries), also consider
    /// the newest eligible timestamp from any attached source.
    pub fn fallback_to_inputs(mut self) -> Self {
        if let Query::Frame {
            fallback_to_inputs, ..
        } = &mut self.query
        {
            *fallback_to_inputs = true;
        }
        self
    }

    /// Limit selected rows before loading payloads, within the backend response limit.
    pub fn with_max_rows(mut self, max_rows: NonZeroUsize) -> Self {
        self.max_rows = max_rows;
        self
    }

    /// Only the first advertised alternative of each source group acquires data.
    /// Catalog changes invalidate this set independently of sample availability.
    pub fn active_sources(&self, catalog: &TopicSnapshot) -> Result<Vec<bool>> {
        let sources = self.sources()?;
        let mut active = vec![false; sources.len()];
        for group in self.groups() {
            if let Some(source) = group.0.iter().find(|source| {
                catalog
                    .topics
                    .iter()
                    .any(|topic| topic.name == source.topic)
            }) {
                let index = sources
                    .iter()
                    .position(|known| known == source)
                    .expect("collected source");
                active[index] = true;
            }
        }
        Ok(active)
    }

    /// Validate remote shape, source identity and independently attached selections.
    /// Index completeness cannot be proven by a client without the recording.
    pub fn validate_result(&self, result: &mut Evaluation, catalog: &[TopicInfo]) -> Result<()> {
        if !result.valid_for.contains(result.cursor) {
            return Err(query_error("invalid plan validity range"));
        }
        let sources = self.sources()?;
        if result.dependencies.len() > sources.len()
            || result.dependencies.iter().enumerate().any(|(i, d)| {
                !sources.contains(&d.source)
                    || result.dependencies[..i]
                        .iter()
                        .any(|other| other.source == d.source)
            })
        {
            return Err(query_error("unknown or duplicate plan dependency"));
        }
        if let Some(missing) = &result.missing
            && (missing.time > result.cursor
                || missing.inputs.is_empty()
                || missing.inputs.len() > self.inputs().len()
                || missing.inputs.windows(2).any(|pair| pair[0] >= pair[1])
                || missing
                    .inputs
                    .iter()
                    .any(|&i| !matches!(self.inputs().get(i), Some((Requirement::Require, _)))))
        {
            return Err(query_error("invalid missing input diagnostics"));
        }
        let mut count = 0;
        let mut bytes = 0u64;
        let mut sample = |sample: &mut Sample| -> Result<()> {
            count += 1;
            if count > self.max_rows.get() {
                return Err(query_error("plan response exceeds record limit"));
            }
            bytes = bytes.saturating_add(sample.record.data.len() as u64);
            if bytes > MAX_PAYLOAD_BYTES {
                return Err(query_error("plan payload exceeds 32 MiB"));
            }
            let known = catalog
                .iter()
                .find(|topic| {
                    topic.name == sample.topic.name && topic.type_info == sample.topic.type_info
                })
                .ok_or_else(|| query_error("plan response topic/schema mismatch"))?;
            if !sources.iter().any(|source| source.topic == known.name) {
                return Err(query_error("undeclared response source"));
            }
            sample.topic.schema = known.schema.clone();
            Ok(())
        };
        let State::Ready(value) = &mut result.state else {
            return Ok(());
        };
        let mut validate_records = |spec: &InputSpec, records: &mut [Sample], time| -> Result<()> {
            if !valid_selection(records, time, &spec.selection) {
                return Err(query_error("invalid temporal selection"));
            }
            for record in records {
                if !spec.source.matches_catalog(&record.topic, catalog) {
                    return Err(query_error("plan record source mismatch"));
                }
                sample(record)?;
            }
            Ok(())
        };
        match (&self.query, value) {
            (Query::Select(spec), Value::Records(records)) => {
                validate_records(spec, records, result.cursor)
            }
            (Query::Frame { inputs, .. }, Value::Frames(frames)) => {
                let frame = match frames.as_mut_slice() {
                    [] => return Ok(()),
                    [frame] => frame,
                    _ => return Err(query_error("plan returned multiple frames")),
                };
                let time = frame.primary.record.time;
                if time > result.cursor
                    || !self
                        .candidates()
                        .any(|source| source.matches_catalog(&frame.primary.topic, catalog))
                {
                    return Err(query_error("invalid frame primary"));
                }
                if frame.inputs.len() != inputs.len() {
                    return Err(query_error("plan input count mismatch"));
                }
                for (state, (role, spec)) in frame.inputs.iter_mut().zip(inputs) {
                    if *role == Requirement::Require
                        && !matches!(state, State::Ready(records) if !records.is_empty())
                    {
                        return Err(query_error("missing required frame input"));
                    }
                    if let State::Ready(records) = state {
                        validate_records(spec, records, time)?;
                    }
                }
                sample(&mut frame.primary)
            }
            _ => Err(query_error("plan result type mismatch")),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.max_rows.get() > MAX_ROWS {
            return Err(query_error("plan row limit exceeds response limit"));
        }
        if self.primaries().len() > 32
            || self.inputs().len() > 32
            || self.candidates().next().is_none()
        {
            return Err(query_error("invalid frame primary or input count"));
        }
        let mut nodes = 1;
        for group in self.groups() {
            let alternatives = group.alternatives()?;
            nodes += alternatives.len();
            if nodes > MAX_NODES {
                return Err(query_error("query plan exceeds 128 nodes"));
            }
            for source in alternatives {
                TopicReference::new(&source.topic)?;
            }
        }
        Ok(())
    }

    pub fn sources(&self) -> Result<Vec<TopicSource>> {
        self.validate()?;
        let mut sources = Vec::new();
        for source in self.groups().flat_map(|group| &group.0) {
            if !sources.contains(source) {
                sources.push(source.clone());
            }
        }
        if sources.len() > 64 {
            return Err(query_error("query plan exceeds 64 sources"));
        }
        Ok(sources)
    }

    pub fn resolve_topics(&mut self, namespace: &str) -> Result<()> {
        self.validate()?;
        let target = TargetIdentity::new(namespace)?;
        match &mut self.query {
            Query::Select(spec) => spec.source.resolve_topics(&target),
            Query::Frame {
                primaries, inputs, ..
            } => {
                for source in primaries {
                    source.resolve_topics(&target)?;
                }
                for (_, input) in inputs {
                    input.source.resolve_topics(&target)?;
                }
                Ok(())
            }
        }
    }

    /// Evaluate with bounded output and at most 65,536 candidate eligibility checks,
    /// shared across primary selections and required inputs.
    pub fn evaluate(
        &self,
        cursor: Time,
        views: &[SourceState],
        load: impl FnMut(usize, usize) -> Result<Arc<RawRecord>>,
    ) -> Result<Evaluation> {
        self.evaluate_at(cursor, views, false, load)
    }

    /// Evaluate live frame preferences and freshness against the current clock.
    pub fn evaluate_live(
        &self,
        now: Time,
        views: &[SourceState],
        load: impl FnMut(usize, usize) -> Result<Arc<RawRecord>>,
    ) -> Result<Evaluation> {
        self.evaluate_at(now, views, true, load)
    }

    fn evaluate_at(
        &self,
        cursor: Time,
        views: &[SourceState],
        live: bool,
        mut load: impl FnMut(usize, usize) -> Result<Arc<RawRecord>>,
    ) -> Result<Evaluation> {
        self.run(cursor, views, live, |locations| {
            locations
                .iter()
                .map(|&(source, slot)| load(source, slot).map_err(|error| error.to_string()))
                .collect()
        })
    }

    /// Selection is index-only. Disk adapters receive all unique locations at
    /// once, allowing payload reads to be grouped by chunk without changing semantics.
    pub fn evaluate_batched(
        &self,
        cursor: Time,
        views: &[SourceState],
        load: impl FnOnce(&[(usize, usize)]) -> Vec<LoadedRecord>,
    ) -> Result<Evaluation> {
        self.run(cursor, views, false, load)
    }

    fn run(
        &self,
        cursor: Time,
        views: &[SourceState],
        live: bool,
        load: impl FnOnce(&[(usize, usize)]) -> Vec<LoadedRecord>,
    ) -> Result<Evaluation> {
        let sources = self.sources()?;
        if sources.len() != views.len() {
            return Err(query_error("plan source count mismatch"));
        }
        let mut evaluator = Evaluator {
            sources: &sources,
            views,
            cursor,
            live,
            used: vec![false; sources.len()],
            truncated: vec![false; sources.len()],
            remaining: self.max_rows.get(),
            work: MAX_CANDIDATES,
            missing: None,
        };
        // Spend both row and payload budgets in priority order, then restore handle order.
        let inputs = self.inputs();
        let mut order: Vec<_> = (0..inputs.len()).collect();
        let state = match &self.query {
            Query::Select(spec) => match evaluator.select(spec, cursor, self.max_rows.get()) {
                State::Ready(records) => State::Ready(Value::Records(records)),
                State::Failed(error) => State::Failed(error),
                State::Pending => State::Pending,
            },
            Query::Frame { max_lag, .. } => evaluator.frame(self, *max_lag, &mut order),
        };
        let mut state = Self::load_selected(state, views, load)?;
        if let State::Ready(Value::Frames(frames)) = &mut state
            && let Some(frame) = frames.first_mut()
        {
            if !order.is_sorted() {
                let ordered =
                    std::mem::replace(&mut frame.inputs, vec![State::Pending; inputs.len()]);
                for (i, input) in order.into_iter().zip(ordered) {
                    frame.inputs[i] = input;
                }
            }
            for ((role, _), input) in inputs.iter().zip(&frame.inputs) {
                if *role == Requirement::Require
                    && let State::Failed(error) = input
                {
                    state = State::Failed(error.clone());
                    break;
                }
            }
        }
        let dependencies = evaluator.dependencies();
        let selection = match &self.query {
            Query::Select(spec) => &spec.selection,
            Query::Frame { max_lag, .. } if live => &Selection::Window {
                before: *max_lag,
                after: Duration::ZERO,
            },
            Query::Frame { .. } => &Selection::latest(),
        };
        let mut valid_for = CursorRange {
            start: Time::zero(),
            end: None,
        };
        let mut bounds: Option<(Time, Time)> = None;
        for index in self
            .candidates()
            .filter_map(|group| group_index(group, &sources, views))
        {
            if index.is_empty() {
                continue;
            }
            let range = selection_range(index, cursor, selection);
            valid_for.start = valid_for.start.max(range.start);
            valid_for.end = match (valid_for.end, range.end) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let first = index.time(0);
            let last = index.time(index.len() - 1);
            bounds = Some(bounds.map_or((first, last), |(a, b)| (a.min(first), b.max(last))));
        }
        Ok(Evaluation {
            cursor,
            valid_for,
            bounds,
            missing: evaluator.missing,
            state,
            dependencies,
        })
    }

    fn load_selected(
        state: State<Value<Reference>>,
        views: &[SourceState],
        load: impl FnOnce(&[(usize, usize)]) -> Vec<LoadedRecord>,
    ) -> Result<State<Value>> {
        let mut seen = BTreeSet::new();
        let mut locations = Vec::new();
        let mut remember = |reference: &Reference| {
            let location = (reference.source, reference.slot);
            if seen.insert(location) {
                locations.push(location);
            }
        };
        match &state {
            State::Ready(Value::Records(records)) => records.iter().for_each(&mut remember),
            State::Ready(Value::Frames(frames)) => {
                for frame in frames {
                    remember(&frame.primary);
                    for input in &frame.inputs {
                        if let State::Ready(records) = input {
                            records.iter().for_each(&mut remember);
                        }
                    }
                }
            }
            _ => {}
        }
        let records = load(&locations);
        if records.len() != locations.len() {
            return Err(query_error("payload loader returned invalid record count"));
        }
        let records: HashMap<_, _> = locations.into_iter().zip(records).collect();
        let mut bytes = 0usize;
        let state = map_state(state, &mut |reference: Reference| {
            let SourceState::Ready(view) = &views[reference.source] else {
                return Err(query_error("selected source is not ready"));
            };
            let record = records[&(reference.source, reference.slot)]
                .as_ref()
                .map_err(query_error)?
                .clone();
            if record.time != reference.time {
                return Err(query_error("payload timestamp differs from selected index"));
            }
            let total = bytes.saturating_add(record.data.len());
            if total as u64 > MAX_PAYLOAD_BYTES {
                return Err(query_error("plan payload exceeds 32 MiB"));
            }
            bytes = total;
            Ok(Sample {
                topic: view.topic.clone(),
                record,
            })
        });
        Ok(state)
    }
}

fn group_index<'a>(
    group: &Source,
    sources: &[TopicSource],
    views: &'a [SourceState],
) -> Option<&'a dyn TimeIndex> {
    for source in &group.0 {
        let i = sources.iter().position(|known| known == source)?;
        match &views[i] {
            SourceState::Absent => continue,
            SourceState::Ready(view) => return Some(view.index.as_ref()),
            _ => return None,
        }
    }
    None
}

fn selection_range(index: &dyn TimeIndex, cursor: Time, selection: &Selection) -> CursorRange {
    let mut range = CursorRange {
        start: Time::zero(),
        end: None,
    };
    let mut constrain = |boundary: &dyn Fn(Time) -> Option<Time>| {
        let lo = index.partition_point(&|time| boundary(time).is_some_and(|t| t <= cursor));
        if lo > 0
            && let Some(start) = boundary(index.time(lo - 1))
        {
            range.start = range.start.max(start);
        }
        if lo < index.len()
            && let Some(end) = boundary(index.time(lo))
        {
            range.end = Some(range.end.map_or(end, |old| old.min(end)));
        }
    };
    let (before, after) = match *selection {
        Selection::AtOrBefore { .. } | Selection::After { .. } => {
            constrain(&Some);
            return range;
        }
        Selection::Window { before, after } => (before, after),
        Selection::Exact
        | Selection::Bracket { .. }
        | Selection::Nearest { .. }
        | Selection::BeforeWithin { .. }
        | Selection::AfterWithin { .. } => {
            return CursorRange {
                start: cursor,
                end: Some(cursor.saturating_add(Duration::from_nanos(1)))
                    .filter(|end| *end > cursor),
            };
        }
    };
    constrain(&|time| Some(time.saturating_sub(after)));
    constrain(&|time| {
        time.duration_since(Time::zero())
            .checked_add(before)?
            .checked_add(Duration::from_nanos(1))
            .map(|d| Time::zero().saturating_add(d))
    });
    range
}

struct Evaluator<'a> {
    sources: &'a [TopicSource],
    views: &'a [SourceState],
    cursor: Time,
    live: bool,
    used: Vec<bool>,
    truncated: Vec<bool>,
    remaining: usize,
    work: usize,
    missing: Option<MissingMatches>,
}

impl<'a> Evaluator<'a> {
    fn dependencies(&self) -> Vec<Dependency> {
        self.sources
            .iter()
            .enumerate()
            .filter(|(i, _)| self.used[*i])
            .map(|(i, source)| {
                let (resolution, coverage, diagnostics) = match &self.views[i] {
                    SourceState::Absent => (State::Ready(()), None, vec![]),
                    SourceState::Pending => (State::Pending, None, vec![]),
                    SourceState::Failed(error) => (State::Failed(error.clone()), None, vec![]),
                    SourceState::Ready(view) if !source.accepts(&view.topic) => (
                        State::Failed(format!(
                            "{}: source schema does not match expected type",
                            source.topic
                        )),
                        Some(view.coverage),
                        view.diagnostics.clone(),
                    ),
                    SourceState::Ready(view) => {
                        let mut coverage = view.coverage;
                        coverage.truncated |= self.truncated[i];
                        (State::Ready(()), Some(coverage), view.diagnostics.clone())
                    }
                };
                Dependency {
                    source: source.clone(),
                    resolution,
                    coverage,
                    diagnostics,
                }
            })
            .collect()
    }

    fn source(&mut self, source: &Source) -> State<Option<(usize, &'a SourceView)>> {
        for candidate in &source.0 {
            let index = self
                .sources
                .iter()
                .position(|known| known == candidate)
                .expect("collected plan source");
            self.used[index] = true;
            match &self.views[index] {
                SourceState::Absent => continue,
                SourceState::Pending => return State::Pending,
                SourceState::Failed(error) => return State::Failed(error.clone()),
                SourceState::Ready(view) => {
                    if !candidate.accepts(&view.topic) {
                        return State::Failed(format!(
                            "{}: source schema does not match expected type",
                            candidate.topic
                        ));
                    }
                    return State::Ready(Some((index, view)));
                }
            }
        }
        State::Ready(None)
    }

    fn select(&mut self, spec: &InputSpec, at: Time, limit: usize) -> State<Vec<Reference>> {
        let (index, view) = match self.source(&spec.source) {
            State::Ready(Some(resolved)) => resolved,
            State::Ready(None) => return State::Ready(vec![]),
            State::Pending => return State::Pending,
            State::Failed(error) => return State::Failed(error),
        };
        let (slots, truncated) = select_indices(view.index.as_ref(), at, &spec.selection, limit);
        let records: Vec<_> = slots
            .map(|slot| Reference {
                source: index,
                slot,
                time: view.index.time(slot),
            })
            .collect();
        self.truncated[index] |= truncated;
        if records.len() > self.remaining || (truncated && records.is_empty()) {
            self.truncated[index] = true;
            return State::Failed("plan exceeds record limit".into());
        }
        self.remaining -= records.len();
        State::Ready(records)
    }

    fn frame(
        &mut self,
        plan: &QueryPlan,
        max_lag: Duration,
        order: &mut [usize],
    ) -> State<Value<Reference>> {
        let inputs = plan.inputs();
        let empty = State::Ready(Value::Frames(vec![]));
        let mut required = vec![];
        let mut preferred = vec![];
        for (i, (role, input)) in inputs.iter().enumerate() {
            match role {
                Requirement::Require => match self.source(&input.source) {
                    State::Ready(Some((_, view))) => required.push((i, view, &input.selection)),
                    State::Ready(None) => return empty,
                    State::Pending => return State::Pending,
                    State::Failed(error) => return State::Failed(error),
                },
                Requirement::Prefer if self.live => {
                    if let State::Ready(Some((source, view))) = self.source(&input.source)
                        && !view.index.is_empty()
                        && !preferred
                            .iter()
                            .any(|&(s, _, selection)| s == source && selection == &input.selection)
                    {
                        preferred.push((source, view, &input.selection));
                    }
                }
                _ => {}
            }
        }

        let mut unavailable = empty;
        let mut winner: Option<Reference> = None;
        for (i, primary) in plan.candidates().enumerate() {
            let fallback = i >= plan.primaries().len();
            let (source, view) = match self.source(primary) {
                State::Ready(Some(resolved)) => resolved,
                State::Ready(None) => continue,
                State::Pending if !self.live && !fallback => return State::Pending,
                State::Pending => {
                    unavailable = State::Pending;
                    continue;
                }
                State::Failed(error) => {
                    if !matches!(unavailable, State::Pending) {
                        unavailable = State::Failed(error);
                    }
                    continue;
                }
            };
            let candidate = match self.best_frame(
                source,
                view.index.as_ref(),
                (self.live && !fallback).then_some(max_lag),
                winner.map(|record| record.time),
                &required,
                if fallback { &[] } else { &preferred },
            ) {
                Ok(Some(candidate)) => candidate,
                Ok(None) => continue,
                Err(error) => return State::Failed(error.to_string()),
            };
            winner = Some(candidate);
            if !fallback && (!self.live || candidate.time >= self.cursor.saturating_sub(max_lag)) {
                break;
            }
        }
        let Some(primary) = winner else {
            return unavailable;
        };
        self.remaining -= 1;
        let inputs = self.attach(inputs, order, primary.time);
        State::Ready(Value::Frames(vec![Frame { primary, inputs }]))
    }

    fn attach(
        &mut self,
        inputs: &[(Requirement, InputSpec)],
        order: &mut [usize],
        at: Time,
    ) -> Vec<State<Vec<Reference>>> {
        order.sort_by_cached_key(|&i| {
            let (role, spec) = &inputs[i];
            let history = spec.selection.is_history();
            let count = if history {
                group_index(&spec.source, self.sources, self.views).map_or(0, |index| {
                    select_indices(index, at, &spec.selection, self.remaining)
                        .0
                        .size_hint()
                        .0
                })
            } else {
                0
            };
            (*role != Requirement::Require, history, count)
        });
        let mut selected = Vec::with_capacity(order.len());
        for (position, &i) in order.iter().enumerate() {
            let (role, spec) = &inputs[i];
            let limit = if spec.selection.is_history() {
                let peers = order[position..]
                    .iter()
                    .take_while(|&&j| {
                        (inputs[j].0 == Requirement::Require) == (*role == Requirement::Require)
                    })
                    .count();
                self.remaining.div_ceil(peers)
            } else {
                self.remaining
            };
            selected.push(self.select(spec, at, limit));
        }
        selected
    }

    fn best_frame(
        &mut self,
        source: usize,
        index: &dyn TimeIndex,
        max_lag: Option<Duration>,
        newer_than: Option<Time>,
        required: &[(usize, &SourceView, &Selection)],
        preferred: &[(usize, &SourceView, &Selection)],
    ) -> Result<Option<Reference>> {
        let end = index.partition_point(&|time| time <= self.cursor);
        if end == 0 {
            return Ok(None);
        }
        let latest = index.time(end - 1);
        // A stalled stream retains only its newest record, never an old scored match.
        let cutoff = max_lag.map(|lag| self.cursor.saturating_sub(lag).min(latest));
        // Check the newest candidate for diagnostics even if no match is possible.
        if required.iter().any(|(_, view, _)| view.index.is_empty()) {
            candidate_eligible(latest, required, &mut self.missing, &mut self.work)?;
            return Ok(None);
        }
        let mut best = None;
        let mut best_score = 0;
        for slot in (0..end).rev() {
            let time = index.time(slot);
            if cutoff.is_some_and(|cutoff| time < cutoff)
                || newer_than.is_some_and(|winner| time <= winner)
            {
                break;
            }
            if !candidate_eligible(time, required, &mut self.missing, &mut self.work)? {
                continue;
            }
            let mut score = 0;
            for &(_, view, selection) in preferred {
                score += usize::from(has_match(view, time, selection, &mut self.work)?);
            }
            if best.is_none() || score > best_score {
                best = Some(Reference { source, slot, time });
                best_score = score;
                if score == preferred.len() {
                    break;
                }
            }
        }
        Ok(best)
    }
}

fn has_match(
    view: &SourceView,
    time: Time,
    selection: &Selection,
    work: &mut usize,
) -> Result<bool> {
    charge_candidate(work)?;
    let (mut slots, _) = select_indices(view.index.as_ref(), time, selection, 1);
    Ok(slots.next().is_some())
}

fn candidate_eligible(
    time: Time,
    constraints: &[(usize, &SourceView, &Selection)],
    missing: &mut Option<MissingMatches>,
    work: &mut usize,
) -> Result<bool> {
    charge_candidate(work)?;
    let mut absent = Vec::new();
    for &(i, view, selection) in constraints {
        if !has_match(view, time, selection, work)? {
            // Only the first rejected candidate needs complete diagnostics.
            if missing.is_some() {
                return Ok(false);
            }
            absent.push(i);
        }
    }
    if absent.is_empty() {
        return Ok(true);
    }
    missing.get_or_insert(MissingMatches {
        time,
        inputs: absent,
    });
    Ok(false)
}

fn charge_candidate(work: &mut usize) -> Result<()> {
    *work = work
        .checked_sub(1)
        .ok_or_else(|| query_error("plan exceeds candidate work limit"))?;
    Ok(())
}

/// Index-only selection. Scalar matches use the last ID at a timestamp.
fn select_indices(
    index: &dyn TimeIndex,
    at: Time,
    selection: &Selection,
    limit: usize,
) -> (impl Iterator<Item = usize>, bool) {
    // A bracket can skip duplicate IDs between its endpoints.
    let slots = |range: std::ops::Range<usize>, extra: Option<usize>, truncated| {
        (range.chain(extra), truncated)
    };
    let upper = index.partition_point(&|time| time <= at);
    let before = upper.checked_sub(1);
    let after = || {
        if upper == index.len() {
            return None;
        }
        let time = index.time(upper);
        Some(index.partition_point(&|t| t <= time) - 1)
    };
    let latest = |start: usize, end: usize| {
        let kept = start.max(end.saturating_sub(limit));
        slots(kept..end, None, kept > start)
    };
    let slot = match *selection {
        Selection::AtOrBefore { count } => return latest(upper.saturating_sub(count.get()), upper),
        Selection::After { count } => {
            let available = (index.len() - upper).min(count.get());
            return slots(upper..upper + available.min(limit), None, available > limit);
        }
        Selection::Window { before, after } => {
            return latest(
                index.partition_point(&|time| time < at.saturating_sub(before)),
                index.partition_point(&|time| time <= at.saturating_add(after)),
            );
        }
        Selection::Exact => before.filter(|&i| index.time(i) == at),
        Selection::BeforeWithin { max_age } => index
            .partition_point(&|time| time < at)
            .checked_sub(1)
            .filter(|&i| at.duration_since(index.time(i)) <= max_age),
        Selection::AfterWithin { max_age } => {
            after().filter(|&i| index.time(i).duration_since(at) <= max_age)
        }
        Selection::Nearest { max_age } => {
            let distance = |&i: &usize| {
                let time = index.time(i);
                time.max(at).duration_since(time.min(at))
            };
            before
                .into_iter()
                .chain(after())
                .min_by_key(distance)
                .filter(|i| distance(i) <= max_age)
        }
        Selection::Bracket { max_gap } => {
            let Some(left) = before else {
                return slots(0..0, None, false);
            };
            if index.time(left) == at {
                Some(left)
            } else if let Some(right) = after()
                && index.time(right).duration_since(index.time(left)) <= max_gap
            {
                return slots(left..left + 1, Some(right), false);
            } else {
                None
            }
        }
    };
    slots(0..0, slot, false)
}

fn map_state<R, T>(
    state: State<Value<R>>,
    load: &mut impl FnMut(R) -> Result<T>,
) -> State<Value<T>> {
    match state {
        State::Pending => State::Pending,
        State::Failed(error) => State::Failed(error),
        State::Ready(Value::Records(records)) => {
            match records.into_iter().map(load).collect::<Result<_>>() {
                Ok(records) => State::Ready(Value::Records(records)),
                Err(error) => State::Failed(error.to_string()),
            }
        }
        State::Ready(Value::Frames(frames)) => {
            let mut mapped = Vec::with_capacity(frames.len());
            for frame in frames {
                let primary = match load(frame.primary) {
                    Ok(primary) => primary,
                    Err(error) => return State::Failed(error.to_string()),
                };
                let inputs = frame
                    .inputs
                    .into_iter()
                    .map(|input| match input {
                        State::Pending => State::Pending,
                        State::Failed(error) => State::Failed(error),
                        State::Ready(records) => {
                            match records.into_iter().map(&mut *load).collect::<Result<_>>() {
                                Ok(records) => State::Ready(records),
                                Err(error) => State::Failed(error.to_string()),
                            }
                        }
                    })
                    .collect();
                mapped.push(Frame { primary, inputs });
            }
            State::Ready(Value::Frames(mapped))
        }
    }
}

fn valid_selection(records: &[Sample], at: Time, selection: &Selection) -> bool {
    if records.windows(2).any(|pair| {
        (pair[0].record.time, pair[0].record.id) > (pair[1].record.time, pair[1].record.id)
    }) {
        return false;
    }
    match selection {
        Selection::AtOrBefore { count } => {
            records.len() <= count.get() && records.iter().all(|r| r.record.time <= at)
        }
        Selection::After { count } => {
            records.len() <= count.get() && records.iter().all(|r| r.record.time > at)
        }
        Selection::Exact => records.len() <= 1 && records.iter().all(|r| r.record.time == at),
        Selection::Nearest { max_age }
        | Selection::BeforeWithin { max_age }
        | Selection::AfterWithin { max_age } => {
            records.len() <= 1
                && records.iter().all(|r| {
                    let time = r.record.time;
                    (at.saturating_sub(*max_age)..=at.saturating_add(*max_age)).contains(&time)
                        && (!matches!(selection, Selection::BeforeWithin { .. }) || time < at)
                        && (!matches!(selection, Selection::AfterWithin { .. }) || time > at)
                })
        }
        Selection::Window { before, after } => records.iter().all(|r| {
            r.record.time >= at.saturating_sub(*before)
                && r.record.time <= at.saturating_add(*after)
        }),
        Selection::Bracket { max_gap } => match records {
            [] => true,
            [one] => one.record.time == at,
            [before, after] => {
                before.record.time < at
                    && after.record.time > at
                    && after.record.time.duration_since(before.record.time) <= *max_gap
            }
            _ => false,
        },
    }
}
