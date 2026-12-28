use std::{collections::HashMap, sync::Arc, time::Duration};

use ros_z::{
    SchemaHash,
    dynamic::{DynamicCdrCodec, DynamicPayload},
    time::Time,
};

use super::{
    Connection, MAX_ROWS, PlanObservation, SourceCoverage, TimeProjection,
    plan::{self, Evaluation, Sample, Selection, Source, State, TopicSource, Value},
    query_error,
    typed::wrap_record,
};
use crate::{Result, SampleRecord, TargetIdentity, TopicReference};

pub struct DynamicTopic<'a>(&'a str);

/// Select a topic whose schema is supplied by the backend.
pub fn dynamic(topic: &str) -> DynamicTopic<'_> {
    DynamicTopic(topic)
}

impl<'a> DynamicTopic<'a> {
    pub fn latest(self) -> DynamicQuery<'a> {
        DynamicQuery(self.0, Selection::latest())
    }

    /// Select the window ending at the cursor, subject to the plan's response limits.
    pub fn window(self, duration: Duration) -> DynamicQuery<'a> {
        DynamicQuery(
            self.0,
            Selection::Window {
                before: duration,
                after: Duration::ZERO,
            },
        )
    }
}

pub struct DynamicQuery<'a>(&'a str, Selection);

impl DynamicQuery<'_> {
    pub fn observe(self, connection: &Connection, namespace: &str) -> Result<DynamicObservation> {
        let topic = TopicReference::new(self.0)?;
        let resolved = topic.resolve(&TargetIdentity::new(namespace)?)?;
        let source = Source::from(TopicSource::new(resolved, TimeProjection::default()));
        let is_window = matches!(self.1, Selection::Window { .. });
        let plan = plan::select(source, self.1);
        let raw = connection
            .backend
            .observe(connection.cursor.clone(), plan)?;
        Ok(DynamicObservation {
            raw,
            is_window,
            topic,
            decoded: HashMap::new(),
            keys: Vec::new(),
            revision: connection.cursor.position().revision,
            last_good: Arc::from([]),
            skipped_times: Vec::new(),
            decode_errors: Vec::new(),
            diagnostics: Vec::new(),
        })
    }
}

type RecordKey = (u64, Option<([u8; 16], i64)>, Time, SchemaHash, bool);
type Record = Arc<SampleRecord<DynamicPayload>>;
type Decoded<T> = std::result::Result<T, String>;

fn key(sample: &Sample) -> RecordKey {
    let record = &sample.record;
    (
        record.id,
        record.publication,
        record.time,
        sample.topic.type_info.hash,
        sample.topic.schema.is_some(),
    )
}

pub struct DynamicObservation {
    raw: PlanObservation,
    is_window: bool,
    topic: TopicReference,
    decoded: HashMap<RecordKey, Decoded<Record>>,
    keys: Vec<RecordKey>,
    revision: u64,
    last_good: Arc<[Record]>,
    skipped_times: Vec<Time>,
    decode_errors: Vec<String>,
    diagnostics: Vec<String>,
}

impl DynamicObservation {
    pub fn raw(&self) -> &PlanObservation {
        &self.raw
    }

    /// Source, coverage and skipped-record messages from the last snapshot.
    pub fn diagnostics(&self) -> &[String] {
        &self.diagnostics
    }

    /// Effective times of undecodable rows in the last successful snapshot, in
    /// selection order. Pending updates and failures preserve them until a seek.
    pub fn skipped_times(&self) -> &[Time] {
        &self.skipped_times
    }

    /// Pending or provisional results reuse the last successful slice in this
    /// cursor revision. A seek clears it. Mixed windows skip corrupt samples;
    /// see [`Self::diagnostics`]. If every selected sample fails, returns an error.
    pub fn snapshot(&mut self) -> Result<Arc<[Record]>> {
        self.snapshot_with(decode)
    }

    fn snapshot_with(
        &mut self,
        decode: impl Fn(&Sample, &TopicReference) -> Decoded<Record>,
    ) -> Result<Arc<[Record]>> {
        let snapshot = self.raw.snapshot();
        let revision = self.raw.cursor.position().revision;
        if self.revision != revision {
            self.reset(revision);
        }
        if snapshot.revision != revision {
            return Ok(self.last_good.clone());
        }
        self.source_diagnostics(&snapshot.evaluation);
        let result = match &snapshot.evaluation.state {
            State::Failed(error) => Err(query_error(error)),
            State::Pending => Ok(self.last_good.clone()),
            State::Ready(_) if !snapshot.evaluation.settled() => Ok(self.last_good.clone()),
            State::Ready(Value::Records(samples)) => {
                self.update(samples, decode);
                self.diagnostics.extend_from_slice(&self.decode_errors);
                match self.decode_errors.first() {
                    Some(error) if self.decode_errors.len() == samples.len() => {
                        Err(query_error(error))
                    }
                    _ => Ok(self.last_good.clone()),
                }
            }
            State::Ready(_) => Err(query_error("expected a record selection")),
        };
        if !self.raw.is_current(&snapshot) {
            self.reset(self.raw.cursor.position().revision);
            return Ok(self.last_good.clone());
        }
        result
    }

    fn reset(&mut self, revision: u64) {
        self.revision = revision;
        self.keys.clear();
        self.decoded.clear();
        self.last_good = Arc::from([]);
        self.skipped_times.clear();
        self.decode_errors.clear();
        self.diagnostics.clear();
    }

    fn source_diagnostics(&mut self, evaluation: &Evaluation) {
        self.diagnostics.clear();
        for dependency in &evaluation.dependencies {
            let topic = &dependency.source.topic;
            if let State::Failed(error) = &dependency.resolution {
                self.diagnostics.push(format!("{topic}: {error}"));
            }
            for message in &dependency.diagnostics {
                self.diagnostics.push(format!("{topic}: {message}"));
            }
            if let Some(coverage) = dependency.coverage {
                if coverage.truncated {
                    self.diagnostics.push(format!(
                        "{topic}: truncated query result (limit: {MAX_ROWS} rows)"
                    ));
                }
                if self.is_window && coverage.source == SourceCoverage::RetentionLimited {
                    self.diagnostics
                        .push(format!("{topic}: limited to retained live history"));
                }
            }
        }
    }

    fn update(
        &mut self,
        samples: &[Sample],
        decode: impl Fn(&Sample, &TopicReference) -> Decoded<Record>,
    ) {
        if self.keys.iter().copied().eq(samples.iter().map(key)) {
            return;
        }

        // Keep successes and failures only for rows in the new selection.
        let mut next = HashMap::with_capacity(samples.len());
        let mut records = Vec::with_capacity(samples.len());
        let mut skipped_times = Vec::new();
        self.keys.clear();
        self.decode_errors.clear();
        for sample in samples {
            let id = key(sample);
            self.keys.push(id);
            let decoded = next.entry(id).or_insert_with(|| {
                self.decoded
                    .remove(&id)
                    .unwrap_or_else(|| decode(sample, &self.topic))
            });
            match decoded {
                Ok(record) => records.push(record.clone()),
                Err(error) => {
                    skipped_times.push(sample.record.time);
                    self.decode_errors.push(format!(
                        "{} at {} ns: {error}",
                        sample.topic.name,
                        sample.record.time.as_nanos()
                    ));
                }
            }
        }
        self.decoded = next;
        if samples.is_empty() || !records.is_empty() {
            self.last_good = records.into();
            self.skipped_times = skipped_times;
        }
    }
}

fn decode(sample: &Sample, topic: &TopicReference) -> Decoded<Record> {
    let schema = sample.topic.schema.as_ref().ok_or_else(|| {
        sample
            .topic
            .error
            .clone()
            .unwrap_or_else(|| "topic schema unavailable".into())
    })?;
    let value =
        DynamicCdrCodec::decode(&sample.record.data, schema).map_err(|error| error.to_string())?;
    Ok(wrap_record(
        &sample.record,
        &sample.topic,
        topic.clone(),
        value,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{
        Backend, Coverage, Cursor, CursorHandle, PlanSnapshot, RawRecord, TopicInfo, TopicList,
        plan::Dependency,
    };
    use ros_z::{Message, message::WireEncoder};

    struct TestBackend(PlanObservation);

    impl Backend for TestBackend {
        fn topics(&self) -> TopicList {
            TopicList(tokio::sync::watch::channel(Arc::default()).1)
        }

        fn observe(&self, _: CursorHandle, plan: plan::QueryPlan) -> Result<PlanObservation> {
            plan.validate()?;
            assert_eq!(plan.sources()?[0].topic, "/robot/test");
            Ok(self.0.clone())
        }
    }

    fn sample(id: u64) -> Sample {
        Sample {
            topic: TopicInfo {
                name: "/robot/test".into(),
                type_info: Time::type_info(),
                schema: Some(Arc::new(Time::schema())),
                error: None,
            },
            record: Arc::new(RawRecord {
                id,
                publication: None,
                time: Time::from_nanos(id as i64),
                source_time: Time::zero(),
                log_time: None,
                data: <Time as Message>::Codec::serialize(&Time::zero())
                    .unwrap()
                    .into(),
            }),
        }
    }

    #[test]
    fn window_reuses_unchanged_rows_and_evicts_removed_rows() -> Result<()> {
        let cursor = CursorHandle::new(Cursor::Live);
        let (raw, sender) = PlanObservation::channel(cursor.clone());
        let connection = Connection {
            backend: Arc::new(TestBackend(raw)),
            cursor,
        };
        let mut observation = dynamic("test")
            .window(Duration::from_secs(1))
            .observe(&connection, "/robot")?;
        let publish = |rows| {
            sender.send_replace(Arc::new(PlanSnapshot {
                revision: 0,
                evaluation: Arc::new(Evaluation::unresolved(
                    Time::zero(),
                    State::Ready(Value::Records(rows)),
                )),
            }))
        };
        assert!(observation.snapshot()?.is_empty());
        publish(vec![sample(1)]);
        let first = observation.snapshot()?;
        publish(vec![sample(1)]);
        assert!(Arc::ptr_eq(&first, &observation.snapshot()?));
        publish(vec![sample(1), sample(2)]);
        let both = observation.snapshot()?;
        assert!(Arc::ptr_eq(&first[0], &both[0]));
        let mut corrupt = sample(4);
        Arc::make_mut(&mut corrupt.record).data = Arc::from([]);
        publish(vec![sample(2), corrupt, sample(5)]);
        let partial = observation.snapshot()?;
        assert_eq!(partial.len(), 2);
        assert!(Arc::ptr_eq(&both[1], &partial[0]));
        assert_eq!(partial[1].effective_time, Time::from_nanos(5));
        assert!(observation.diagnostics()[0].contains("4 ns"));
        assert_eq!(observation.skipped_times(), &[Time::from_nanos(4)]);
        assert!(Arc::ptr_eq(&partial, &observation.snapshot()?));
        assert_eq!(observation.diagnostics().len(), 1);
        let mut failed = sample(6);
        Arc::make_mut(&mut failed.record).data = Arc::from([]);
        publish(vec![failed]);
        assert!(observation.snapshot().is_err());
        assert_eq!(observation.skipped_times(), &[Time::from_nanos(4)]);
        publish(vec![sample(1), sample(2), sample(3)]);
        let restored = observation.snapshot()?;
        assert!(observation.diagnostics().is_empty());
        assert!(!Arc::ptr_eq(&first[0], &restored[0]));
        assert!(observation.skipped_times().is_empty());
        connection.cursor.set(Cursor::At(Time::zero()));
        assert!(observation.snapshot()?.is_empty());
        Ok(())
    }

    #[test]
    fn pending_and_provisional_results_retain_only_this_revisions_success() -> Result<()> {
        let cursor = CursorHandle::new(Cursor::At(Time::from_nanos(10)));
        let (raw, sender) = PlanObservation::channel(cursor.clone());
        let connection = Connection {
            backend: Arc::new(TestBackend(raw)),
            cursor,
        };
        let mut observation = dynamic("test").latest().observe(&connection, "/robot")?;
        let publish = |state, dependencies| {
            let mut evaluation = Evaluation::unresolved(Time::zero(), state);
            evaluation.dependencies = dependencies;
            sender.send_replace(Arc::new(PlanSnapshot {
                revision: connection.cursor.position().revision,
                evaluation: Arc::new(evaluation),
            }));
        };
        publish(State::Ready(Value::Records(vec![sample(1)])), vec![]);
        let first = observation.snapshot()?;
        let mut corrupt = sample(2);
        Arc::make_mut(&mut corrupt.record).data = Arc::from([]);
        publish(State::Ready(Value::Records(vec![corrupt])), vec![]);
        assert!(observation.snapshot().is_err());
        assert!(observation.diagnostics()[0].contains("2 ns"));
        connection.cursor.advance(Time::from_nanos(11));
        publish(State::Pending, vec![]);
        assert!(Arc::ptr_eq(&first, &observation.snapshot()?));
        let dependency = Dependency {
            source: TopicSource::new("/robot/test", TimeProjection::default()),
            resolution: State::Pending,
            coverage: Some(Coverage {
                source: SourceCoverage::RetentionLimited,
                truncated: true,
            }),
            diagnostics: vec!["source warning".into()],
        };
        publish(
            State::Ready(Value::Records(vec![])),
            vec![dependency.clone()],
        );
        assert!(Arc::ptr_eq(&first, &observation.snapshot()?));
        let messages = observation.diagnostics().join(" ");
        assert!(
            messages.contains("source warning")
                && messages.contains("4096")
                && !messages.contains("retained")
        );
        let mut history = dynamic("test")
            .window(Duration::from_secs(1))
            .observe(&connection, "/robot")?;
        history.snapshot()?;
        assert!(history.diagnostics().join(" ").contains("retained"));
        publish(
            State::Failed("offline".into()),
            vec![Dependency {
                resolution: State::Failed("unavailable".into()),
                ..dependency
            }],
        );
        assert!(observation.snapshot().is_err());
        assert!(observation.diagnostics()[0].contains("unavailable"));
        connection.cursor.set(Cursor::At(Time::zero()));
        publish(State::Pending, vec![]);
        assert!(observation.snapshot()?.is_empty());
        assert!(observation.diagnostics().is_empty());
        Ok(())
    }

    #[test]
    fn seek_during_decode_discards_obsolete_data_and_errors() -> Result<()> {
        for fail in [false, true] {
            let cursor = CursorHandle::new(Cursor::Live);
            let (raw, sender) = PlanObservation::channel(cursor.clone());
            let connection = Connection {
                backend: Arc::new(TestBackend(raw)),
                cursor,
            };
            let mut observation = dynamic("test").latest().observe(&connection, "/robot")?;
            sender.send_replace(Arc::new(PlanSnapshot {
                revision: 0,
                evaluation: Arc::new(Evaluation::unresolved(
                    Time::zero(),
                    State::Ready(Value::Records(vec![sample(1)])),
                )),
            }));
            let records = observation.snapshot_with(|sample, topic| {
                connection.cursor.set(Cursor::At(Time::zero()));
                if fail {
                    Err("obsolete decode".into())
                } else {
                    decode(sample, topic)
                }
            })?;
            assert!(records.is_empty());
            assert!(observation.diagnostics().is_empty());
            assert!(observation.snapshot()?.is_empty());
        }
        Ok(())
    }
}
