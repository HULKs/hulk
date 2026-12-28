use super::*;
use crate::serve_queries;
use mcap::{Channel, WriteOptions};
use ros_z::{Message, context::ContextBuilder, message::WireEncoder, node::Node, time::Time};
use ros_z_debug::query::{
    plan::{
        self, Evaluation, Frame, InputSpec, QueryPlan, Requirement, Sample, Selection, Source,
        State, TopicSource, Value,
    },
    remote::{Request, Response, encode, query_key},
    *,
};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    runtime::Runtime,
    sync::{oneshot, watch},
    task::JoinHandle,
};
use uuid::Uuid;

const DEFAULT_INDEX_BYTES: usize = 1024 * 1024 * 1024;

impl QueryRecording {
    fn with_index_budget(self, bytes: usize) -> Result<Self> {
        self.cache.state.lock().set_budget(bytes)?;
        Ok(self)
    }

    fn query_plan(
        &mut self,
        plan: &QueryPlan,
        cursor: Time,
        mut emit: impl FnMut(Evaluation) -> bool,
    ) -> Result<()> {
        let mut query = PendingQuery::new(self, plan.clone(), cursor)?;
        while let Some(source) = query.advance(self, &mut emit)? {
            let guard = Arc::clone(&self.cache.builds).try_lock_owned()?;
            query.build(self, source, guard)?;
        }
        Ok(())
    }

    fn decoded_chunks(&self) -> usize {
        self.recording.decoded_chunks + self.cache.state.lock().stats.decoded_chunks
    }

    fn index_stats(&self) -> (usize, usize) {
        let cache = self.cache.state.lock();
        (cache.entries.len(), cache.bytes)
    }

    fn with_index_workers(mut self, workers: usize) -> Self {
        assert!((1..=INDEX_WORKERS).contains(&workers));
        self.index_workers = workers;
        self
    }

    fn has_index(&self, source: &TopicSource) -> bool {
        self.channel(&source.topic).is_ok_and(|channel| {
            self.cache
                .state
                .lock()
                .entries
                .contains_key(&(self.owner, (channel, source.projection.clone())))
        })
    }
}

fn fixture(message_indexes: bool) -> NamedTempFile {
    fixture_records(
        message_indexes,
        true,
        &[
            (0, 10, 110, 210),
            (0, 20, 120, 220),
            (0, 30, 130, 230),
            (1, 20, 520, 920),
            (1, 10, 510, 930),
        ],
    )
}

fn channels<T: Message>(topics: &[&str]) -> Vec<Arc<Channel<'static>>> {
    let bundle = T::schema();
    let hash = ros_z_schema::compute_hash(&bundle).unwrap();
    let schema = Arc::new(mcap::Schema {
        id: 1,
        name: T::type_name(),
        encoding: "ros-z-schema-json".into(),
        data: Cow::Owned(serde_json::to_vec(&bundle).unwrap()),
    });
    topics
        .iter()
        .enumerate()
        .map(|(id, topic)| {
            Arc::new(Channel {
                id: id as u16 + 1,
                topic: (*topic).into(),
                schema: Some(schema.clone()),
                message_encoding: "ros-z-cdr".into(),
                metadata: BTreeMap::from([
                    ("ros_z.type_name".into(), T::type_name()),
                    ("ros_z.schema_hash".into(), hash.to_hash_string()),
                ]),
            })
        })
        .collect()
}

pub(crate) fn fixture_records(
    message_indexes: bool,
    flush_each: bool,
    records: &[(usize, u64, u64, u64)],
) -> NamedTempFile {
    let file = NamedTempFile::new().unwrap();
    let channels = channels::<Time>(&["images", "detections"]);
    let mut writer = WriteOptions::new()
        .chunk_size(None)
        .emit_message_indexes(message_indexes)
        .create(file.reopen().unwrap())
        .unwrap();
    for (sequence, &(channel, stamp, source, log)) in records.iter().enumerate() {
        writer
            .write(&mcap::Message {
                channel: channels[channel].clone(),
                sequence: sequence as u32,
                log_time: log,
                publish_time: source,
                data: Cow::Owned(
                    <Time as Message>::Codec::serialize(
                        &Time::zero().saturating_add(Duration::from_nanos(stamp)),
                    )
                    .unwrap(),
                ),
            })
            .unwrap();
        if flush_each {
            writer.flush().unwrap();
        }
    }
    writer.finish().unwrap();
    file
}

fn index_cache() -> Arc<IndexCache> {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    let runtime = RUNTIME.get_or_init(|| Runtime::new().unwrap());
    let _entered = runtime.enter();
    let (cache, _cleanup) = IndexCache::new(DEFAULT_INDEX_BYTES).unwrap();
    Arc::new(cache)
}

fn open(file: &Path) -> QueryRecording {
    QueryRecording::new(
        Recording::open(file, "/replay").unwrap(),
        "fixture".into(),
        CancellationToken::new(),
        index_cache(),
    )
    .unwrap()
}

fn projected(topic: &str) -> TopicSource {
    TopicSource::new(
        format!("/replay/{topic}"),
        TimeProjection::field("", TimeEncoding::RosZTime).unwrap(),
    )
}

fn image_plan(role: Requirement, selection: Selection) -> QueryPlan {
    let input = InputSpec {
        source: projected("detections").into(),
        selection,
    };
    plan::frame(
        vec![projected("images").into()],
        vec![(role, input)],
        Duration::from_secs(1),
    )
}

/// Collect the actual progressive plan path; never prebuild indexes in tests.
fn finish(recording: &mut QueryRecording, query: &QueryPlan, time: Time) -> Evaluation {
    let mut result = None;
    recording
        .query_plan(query, time, |evaluation| {
            result = Some(evaluation);
            true
        })
        .unwrap();
    let result = result.unwrap();
    assert!(result.settled());
    result
}

fn frames(result: &Evaluation) -> &[Frame] {
    let State::Ready(Value::Frames(frames)) = &result.state else {
        panic!("expected frames: {result:?}")
    };
    frames
}

fn input(frame: &Frame, index: usize) -> &[Sample] {
    let State::Ready(records) = &frame.inputs[index] else {
        panic!("unresolved input")
    };
    records
}

fn set_publisher(sample: &mut Sample, publisher: [u8; 16]) {
    Arc::make_mut(&mut sample.record)
        .publication
        .as_mut()
        .unwrap()
        .0 = publisher;
}

fn normalize_publications(result: &mut Evaluation, publisher: [u8; 16]) {
    let State::Ready(Value::Frames(frames)) = &mut result.state else {
        panic!("frames")
    };
    for frame in frames {
        set_publisher(&mut frame.primary, publisher);
        for input in &mut frame.inputs {
            let State::Ready(samples) = input else {
                continue;
            };
            for sample in samples {
                set_publisher(sample, publisher);
            }
        }
    }
}

#[test]
fn publication_ids_are_scoped_to_recording_instances_and_stable_across_queries() {
    let file = fixture(true);
    let mut first = open(file.path());
    let mut second = open(file.path());
    let plan = image_plan(Requirement::Require, Selection::Exact);
    let query = |recording: &mut QueryRecording, time| {
        let result = finish(recording, &plan, Time::from_nanos(time));
        let Response::PlanData(result) =
            remote::decode(&encode(&Response::PlanData(result)).unwrap()).unwrap()
        else {
            panic!("plan response")
        };
        let publisher = *Uuid::parse_str(&recording.info.instance)
            .unwrap()
            .as_bytes();
        let frame = &frames(&result)[0];
        std::iter::once(&frame.primary)
            .chain(input(frame, 0))
            .map(|sample| {
                assert_eq!(
                    sample.record.publication,
                    Some((publisher, sample.record.id as i64))
                );
                let decoded = decode_record::<Time>(&sample.record, &sample.topic).unwrap();
                (sample.record.id, decoded.publication_id, decoded.value)
            })
            .collect::<Vec<_>>()
    };
    let original = query(&mut first, 20);
    let reopened = query(&mut second, 20);
    assert_eq!(original.len(), 2);
    for (a, b) in original.iter().zip(reopened.iter()) {
        assert_eq!(a.0, b.0);
        assert_eq!(a.2, b.2);
        assert_ne!(a.1, b.1);
    }
    assert_ne!(original[0].1, original[1].1);
    assert_ne!(original, query(&mut first, 10));
    assert_eq!(original, query(&mut first, 20));
    assert_eq!(reopened, query(&mut second, 20));
}

#[test]
fn progressive_indexes_preserve_file_order_ties_and_reuse_loaded_chunks() {
    for message_indexes in [false, true] {
        let file = fixture_records(
            message_indexes,
            false,
            &[
                (0, 20, 220, 400),
                (0, 10, 110, 300),
                (1, 10, 800, 100),
                (1, 20, 900, 200),
                (0, 20, 225, 50),
                (1, 20, 905, 25),
            ],
        );
        let mut recording = open(file.path());
        let plan = image_plan(Requirement::Require, Selection::Exact);
        let result = finish(&mut recording, &plan, Time::from_nanos(20));
        let frame = &frames(&result)[0];
        assert_eq!(frame.primary.record.source_time, Time::from_nanos(225));
        assert_eq!(input(frame, 0)[0].record.source_time, Time::from_nanos(905));
        assert_eq!(
            result.bounds,
            Some((Time::from_nanos(10), Time::from_nanos(20)))
        );
        assert_eq!(
            recording.decoded_chunks(),
            3,
            "two progressive index scans, one payload load"
        );
        assert_eq!(recording.index_stats(), (2, 6 * 16));
        finish(&mut recording, &plan, Time::from_nanos(10));
        assert_eq!(
            recording.decoded_chunks(),
            3,
            "both indexes and payload chunk reused"
        );
        assert_eq!(recording.cache.state.lock().stats.projected_messages, 6);
    }
}

#[test]
fn index_budget_evicts_lru_and_pins_active_plan_sources() {
    let file = fixture(true);
    let raw = TopicSource::new("/replay/images", TimeProjection::SourceTime);
    let images = projected("images");
    let detections = projected("detections");
    let query = |source: TopicSource| plan::frame(vec![source.into()], vec![], Duration::ZERO);
    let time = Time::from_nanos(1000);
    for optional in [false, true] {
        let mut recording = open(file.path()).with_index_budget(64).unwrap();
        finish(&mut recording, &query(detections.clone()), time);
        let primary = if optional {
            image_plan(Requirement::Include, Selection::Exact)
        } else {
            plan::frame(
                vec![Source::first_present([images.clone(), detections.clone()])],
                vec![],
                Duration::ZERO,
            )
        };
        let result = finish(&mut recording, &primary, time);
        assert!(matches!(result.state, State::Ready(_)));
        assert!(recording.has_index(&images));
        assert!(!recording.has_index(&detections));
    }
    let mut recording = open(file.path()).with_index_budget(96).unwrap();
    for source in [
        images.clone(),
        raw.clone(),
        images.clone(),
        detections.clone(),
    ] {
        finish(&mut recording, &query(source), time);
    }
    assert!(recording.has_index(&images));
    assert!(!recording.has_index(&raw));
    assert!(recording.has_index(&detections));
    assert!(recording.index_stats().1 <= 96);
    let mut recording = open(file.path()).with_index_budget(64).unwrap();
    finish(&mut recording, &query(detections.clone()), time);
    let result = finish(
        &mut recording,
        &image_plan(Requirement::Require, Selection::Exact),
        time,
    );
    assert!(matches!(result.state,State::Failed(error) if error.contains("--index-cache-mib")));
    assert!(recording.has_index(&detections));
    assert!(!recording.has_index(&images));
    assert_eq!(recording.index_stats(), (1, 32));
    assert_eq!(
        frames(&finish(&mut recording, &query(images.clone()), time)).len(),
        1
    );
    let mut recording = recording.with_index_budget(80).unwrap();
    let spec = InputSpec {
        source: detections.into(),
        selection: Selection::Exact,
    };
    let plan = plan::frame(
        vec![images.into()],
        vec![
            (Requirement::Require, spec.clone()),
            (Requirement::Include, spec),
        ],
        Duration::ZERO,
    );
    assert_eq!(
        frames(&finish(&mut recording, &plan, time))[0].inputs.len(),
        2
    );
    assert_eq!(
        recording.index_stats(),
        (2, 80),
        "duplicate inputs share an index"
    );
}

#[test]
fn parallel_indexes_match_serial_across_chunks_duplicates_and_rejected_times() {
    let data: Vec<_> = (0..256u64)
        .map(|i| {
            (
                (i % 2) as usize,
                if i % 19 == 0 { u64::MAX } else { i * 17 % 31 },
                1000 + i,
                3000 - i,
            )
        })
        .collect();
    for message_indexes in [false, true] {
        let file = fixture_records(message_indexes, true, &data);
        let mut serial = open(file.path()).with_index_workers(1);
        let mut parallel = open(file.path()).with_index_workers(4);
        let plan = image_plan(
            Requirement::Require,
            Selection::AtOrBefore {
                count: NonZeroUsize::new(3).unwrap(),
            },
        );
        for time in (0..35).chain((0..35).rev()) {
            let expected = finish(&mut serial, &plan, Time::from_nanos(time));
            let mut actual = finish(&mut parallel, &plan, Time::from_nanos(time));
            assert!(
                actual
                    .dependencies
                    .iter()
                    .any(|d| !d.diagnostics.is_empty())
            );
            let publisher = *Uuid::parse_str(&serial.info.instance).unwrap().as_bytes();
            normalize_publications(&mut actual, publisher);
            assert_eq!(
                serde_json::to_value(expected).unwrap(),
                serde_json::to_value(actual).unwrap()
            );
        }
        assert_eq!(
            parallel.cache.state.lock().stats.projected_messages,
            serial.cache.state.lock().stats.projected_messages
        );
        assert_eq!(parallel.index_stats(), serial.index_stats());
        assert_eq!(parallel.decoded_chunks(), serial.decoded_chunks());
    }
}

#[test]
fn worker_failure_discards_builders_without_cancelling_the_recording() {
    let file = fixture_records(
        true,
        true,
        &[
            (0, 10, 100, 100),
            (0, 20, u64::MAX, 200),
            (0, 30, 300, 300),
            (1, 10, 400, 400),
            (1, 20, 500, 500),
        ],
    );
    let cancel = CancellationToken::new();
    let mut recording = QueryRecording::new(
        Recording::open(file.path(), "/replay").unwrap(),
        "failure".into(),
        cancel.clone(),
        index_cache(),
    )
    .unwrap();
    let result = finish(
        &mut recording,
        &plan::frame(vec![projected("images").into()], vec![], Duration::ZERO),
        Time::from_nanos(1000),
    );
    let State::Failed(error) = result.state else {
        panic!("expected index failure")
    };
    assert!(!error.contains("cancelled"), "originating error: {error}");
    assert!(!cancel.is_cancelled());
    assert_eq!(recording.index_stats(), (0, 0));
    let plan = plan::frame(
        vec![TopicSource::new("/replay/detections", TimeProjection::SourceTime).into()],
        vec![],
        Duration::ZERO,
    );
    assert_eq!(
        frames(&finish(&mut recording, &plan, Time::from_nanos(1000)))[0]
            .primary
            .record
            .source_time,
        Time::from_nanos(500)
    );
    cancel.cancel();
    assert!(
        recording
            .query_plan(&plan, Time::from_nanos(1000), |_| true)
            .is_err()
    );
}

#[test]
fn exact_and_before_inputs_ignore_publication_time_and_reuse_indexes() {
    for indexes in [false, true] {
        let file = fixture(indexes);
        let mut recording = open(file.path());
        assert_eq!(recording.info.start, Time::from_nanos(210));
        assert_eq!(recording.decoded_chunks(), 0);
        assert_eq!(recording.index_stats(), (0, 0));
        let plan = image_plan(Requirement::Require, Selection::Exact);
        let result = finish(&mut recording, &plan, Time::from_nanos(30));
        assert_eq!(frames(&result)[0].primary.record.time, Time::from_nanos(20));
        assert_eq!(
            input(&frames(&result)[0], 0)[0].record.source_time,
            Time::from_nanos(520)
        );
        let decoded = recording.cache.state.lock().stats.projected_messages;
        for time in [10, 20, 30, 10] {
            assert_eq!(
                frames(&finish(&mut recording, &plan, Time::from_nanos(time)))[0]
                    .primary
                    .record
                    .time,
                Time::from_nanos(time.min(20))
            );
        }
        assert_eq!(
            recording.cache.state.lock().stats.projected_messages,
            decoded
        );
        let result = finish(
            &mut recording,
            &image_plan(Requirement::Require, Selection::latest()),
            Time::from_nanos(30),
        );
        assert_eq!(frames(&result)[0].primary.record.time, Time::from_nanos(30));
        assert_eq!(
            input(&frames(&result)[0], 0)[0].record.time,
            Time::from_nanos(20)
        );
        let bad = plan::frame(
            vec![
                TopicSource::new(
                    "/replay/images",
                    TimeProjection::field(".missing", TimeEncoding::RosZTime).unwrap(),
                )
                .into(),
            ],
            vec![],
            Duration::ZERO,
        );
        assert!(matches!(
            finish(&mut recording, &bad, Time::from_nanos(20)).state,
            State::Failed(_)
        ));
    }
}

#[test]
fn pending_primary_blocks_cached_fallback_until_its_index_is_ready() {
    let file = fixture_records(true, true, &[(0, 20, 120, 220), (1, 10, 510, 930)]);
    let mut recording = open(file.path());
    let fallback = Source::from(projected("detections"));
    let time = Time::from_nanos(20);
    finish(
        &mut recording,
        &plan::frame(vec![fallback.clone()], vec![], Duration::ZERO),
        time,
    );
    let plan = plan::frame(
        vec![projected("images").into(), fallback],
        vec![],
        Duration::ZERO,
    );
    let mut updates = Vec::new();
    recording
        .query_plan(&plan, time, |result| {
            updates.push(result);
            true
        })
        .unwrap();
    assert_eq!(updates.len(), 2);
    assert!(matches!(updates[0].state, State::Pending));
    assert_eq!(frames(&updates[1])[0].primary.record.time, time);

    let earlier = finish(&mut recording, &plan, Time::from_nanos(19));
    assert_eq!(frames(&earlier)[0].primary.topic.name, "/replay/detections");
    assert_eq!(earlier.valid_for.end, Some(time));
}

#[test]
fn nearest_uses_projected_time_and_loads_only_winning_payloads() {
    let file = fixture_records(
        true,
        true,
        &[
            (0, 10, 110, 210),
            (0, 20, 120, 220),
            (1, 7, 507, 907),
            (1, 12, 512, 912),
        ],
    );
    let mut recording = open(file.path());
    let nearest = |age| {
        image_plan(
            Requirement::Require,
            Selection::Nearest {
                max_age: Duration::from_nanos(age),
            },
        )
    };
    let cursor = Time::from_nanos(20);
    let rejected = finish(&mut recording, &nearest(1), cursor);
    assert!(frames(&rejected).is_empty());
    assert_eq!(recording.recording.decoded_chunks, 0);

    let result = finish(&mut recording, &nearest(2), cursor);
    let frame = &frames(&result)[0];
    assert_eq!(frame.primary.record.time, Time::from_nanos(10));
    let detection = &input(frame, 0)[0].record;
    assert_eq!(detection.time, Time::from_nanos(12));
    assert_eq!(detection.source_time, Time::from_nanos(512));
    assert_eq!(detection.log_time, Some(Time::from_nanos(912)));
    assert_eq!(recording.recording.decoded_chunks, 2);
}

#[test]
fn plan_publishes_primary_before_optional_indexes_and_keeps_failures_local() {
    let file = fixture(true);
    let mut recording = open(file.path());
    let detections = Source::from(projected("detections"));
    let invalid = Source::from(TopicSource::new(
        "/replay/detections",
        TimeProjection::field(".missing", TimeEncoding::RosZTime).unwrap(),
    ));
    let query = plan::frame(
        vec![projected("images").into()],
        vec![
            (
                Requirement::Prefer,
                InputSpec {
                    source: detections,
                    selection: Selection::Exact,
                },
            ),
            (
                Requirement::Include,
                InputSpec {
                    source: invalid,
                    selection: Selection::Exact,
                },
            ),
        ],
        Duration::from_secs(1),
    );
    let catalog = recording.info.topics.clone();
    let mut partial = false;
    let mut complete = false;
    recording
        .query_plan(&query, Time::from_nanos(15), |result| {
            let bytes = encode(&Response::PlanData(result)).unwrap();
            let Response::PlanData(mut result) = remote::decode(&bytes).unwrap() else {
                panic!("expected plan data")
            };
            query.validate_result(&mut result, &catalog).unwrap();
            if let State::Ready(Value::Frames(frames)) = &result.state {
                assert_eq!(frames[0].primary.record.time, Time::from_nanos(10));
                partial |= matches!(frames[0].inputs[0], State::Pending);
                complete |= matches!(&frames[0].inputs[0],State::Ready(records) if records.len()==1)
                    && matches!(frames[0].inputs[1], State::Failed(_));
            }
            true
        })
        .unwrap();
    assert!(partial && complete);
}

async fn ready(observation: &PlanObservation, time: i64) -> Arc<Evaluation> {
    let mut updates = observation.subscribe_updates();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            updates.borrow_and_update();
            let snapshot = observation.snapshot();
            if observation.is_current(&snapshot)
                && snapshot.evaluation.settled()
                && let State::Ready(Value::Frames(frames)) = &snapshot.evaluation.state
                && frames
                    .first()
                    .is_some_and(|frame| frame.primary.record.time == Time::from_nanos(time))
            {
                return snapshot.evaluation.clone();
            }
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("query failed: {:?}", observation.snapshot()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_plans_and_independent_cursors_work_without_replay_publishers() {
    let file = fixture(true);
    let node = test_node("query_server").await;
    let (stop, server) = start_server(node.clone(), &file, "test");
    let remote = connect_remote(node.clone()).await;
    assert_eq!(remote.topics().snapshot().topics.len(), 2);
    let first = CursorHandle::new(Cursor::At(Time::from_nanos(10)));
    let a = remote
        .observe(
            first.clone(),
            image_plan(Requirement::Require, Selection::Exact),
        )
        .unwrap();
    let b = remote
        .observe(
            CursorHandle::new(Cursor::At(Time::from_nanos(30))),
            image_plan(Requirement::Require, Selection::Exact),
        )
        .unwrap();
    ready(&a, 10).await;
    let result = ready(&b, 20).await;
    assert_eq!(
        result.bounds,
        Some((Time::from_nanos(10), Time::from_nanos(30)))
    );
    assert_eq!(
        remote.bounds(),
        (Time::from_nanos(10), Time::from_nanos(930))
    );
    let old = a.snapshot();
    first.set(Cursor::At(Time::from_nanos(30)));
    assert!(!a.is_current(&old));
    ready(&a, 20).await;
    first.set(Cursor::At(Time::from_nanos(10)));
    ready(&a, 10).await;
    ready(&b, 20).await;
    let preferred = remote
        .observe(
            CursorHandle::new(Cursor::At(Time::from_nanos(30))),
            image_plan(Requirement::Prefer, Selection::Exact),
        )
        .unwrap();
    let result = ready(&preferred, 30).await;
    assert!(input(&frames(&result)[0], 0).is_empty());
    assert_eq!(node.graph().lock().publishers().count(), 0);
    stop.send(()).unwrap();
    server.await.unwrap();
    let (stop, server) = start_server(node, &file, "replacement");
    first.set(Cursor::At(Time::from_nanos(20)));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !remote.needs_reconnect() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(()).unwrap();
    server.await.unwrap();
}

async fn test_node(name: &str) -> Arc<Node> {
    let context = ContextBuilder::isolated_for_test().build().await.unwrap();
    Arc::new(
        context
            .create_node(name)
            .with_namespace("/replay")
            .build()
            .await
            .unwrap(),
    )
}

fn start_server(
    node: Arc<Node>,
    file: &NamedTempFile,
    name: &str,
) -> (oneshot::Sender<()>, JoinHandle<()>) {
    let recording = Recording::open(file.path(), "/replay").unwrap();
    let name = name.to_owned();
    let (stop, shutdown) = oneshot::channel();
    let server = tokio::spawn(async move {
        serve_queries(&node, recording, name, index_cache(), async {
            let _ = shutdown.await;
        })
        .await
        .unwrap();
    });
    (stop, server)
}

async fn connect_remote(node: Arc<Node>) -> Arc<RemoteMcap> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(remote) = RemoteMcap::connect(node.clone(), "/replay").await {
                return Arc::new(remote);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_reuses_ranges_and_detects_replacement_while_paused() {
    let file = fixture(true);
    let CountedServer {
        remote,
        mut requests,
        instance,
        release,
        task,
    } = counted_server(open(file.path())).await;
    let cursor = CursorHandle::new(Cursor::At(Time::from_nanos(10)));
    let observation = remote
        .observe(
            cursor.clone(),
            image_plan(Requirement::Require, Selection::Exact),
        )
        .unwrap();
    let first = ready(&observation, 10).await;
    for time in 11..20 {
        cursor.advance(Time::from_nanos(time));
        tokio::task::yield_now().await;
    }
    for time in [19, 12, 18, 10] {
        cursor.set(Cursor::At(Time::from_nanos(time)));
        assert!(Arc::ptr_eq(&first, &ready(&observation, 10).await));
    }
    assert_eq!(
        *requests.borrow(),
        1,
        "in-range playback must not refetch payloads"
    );
    cursor.set(Cursor::At(Time::from_nanos(20)));
    tokio::time::timeout(Duration::from_secs(5), async {
        while *requests.borrow_and_update() < 2 {
            requests.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        observation.snapshot().evaluation.state,
        State::Pending
    ));
    cursor.set(Cursor::At(Time::from_nanos(10)));
    release.send(()).unwrap();
    ready(&observation, 10).await;
    assert_eq!(
        *requests.borrow(),
        3,
        "obsolete seek response must not become current"
    );
    cursor.set(Cursor::At(Time::from_nanos(20)));
    assert!(ready(&observation, 20).await.missing.is_none());
    cursor.set(Cursor::At(Time::from_nanos(30)));
    let incomplete = ready(&observation, 20).await;
    assert_eq!(
        incomplete.missing.as_ref().unwrap().time,
        Time::from_nanos(30)
    );
    assert_eq!(incomplete.valid_for.end, None);
    assert_eq!(*requests.borrow(), 5);
    instance.send_replace("replacement".into());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !remote.needs_reconnect()
            || !matches!(observation.snapshot().evaluation.state, State::Failed(_))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*requests.borrow(), 5);
    task.abort();
}

struct CountedServer {
    remote: RemoteMcap,
    requests: watch::Receiver<usize>,
    instance: watch::Sender<String>,
    release: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

async fn counted_server(mut recording: QueryRecording) -> CountedServer {
    let node = test_node("cache_test").await;
    let key = query_key("/replay");
    let queryable = node
        .session()
        .declare_queryable(key.clone())
        .complete(true)
        .await
        .unwrap();
    let (instance, current_instance) = watch::channel(recording.info.instance.clone());
    let (count, requests) = watch::channel(0usize);
    let (release, delayed) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut delayed = Some(delayed);
        while let Ok(incoming) = queryable.recv_async().await {
            let command = Request::decode(&incoming.payload().unwrap().to_bytes()).unwrap();
            let response = match command {
                Request::Plan { cursor, plan, .. } => {
                    count.send_modify(|count| *count += 1);
                    if cursor == Time::from_nanos(20)
                        && let Some(delayed) = delayed.take()
                    {
                        delayed.await.unwrap();
                    }
                    Response::PlanData(finish(&mut recording, &plan, cursor))
                }
                Request::Catalog => {
                    let mut info = recording.info.clone();
                    info.instance = current_instance.borrow().clone();
                    Response::Catalog(info)
                }
            };
            incoming
                .reply(&key, encode(&response).unwrap())
                .await
                .unwrap();
        }
    });
    let remote = RemoteMcap::connect(node, "/replay").await.unwrap();
    CountedServer {
        remote,
        requests,
        instance,
        release,
        task,
    }
}

#[test]
fn oversized_cache_chunk_is_loaded_once_for_multiple_selected_records() {
    let file = NamedTempFile::new().unwrap();
    let channels = channels::<String>(&["images", "padding"]);
    let mut writer = WriteOptions::new()
        .chunk_size(None)
        .create(file.reopen().unwrap())
        .unwrap();
    writer
        .write(&mcap::Message {
            channel: channels[1].clone(),
            sequence: 0,
            log_time: 1000,
            publish_time: 1000,
            data: Cow::Owned(
                <String as Message>::Codec::serialize(&"x".repeat(33 * 1024 * 1024)).unwrap(),
            ),
        })
        .unwrap();
    for time in 1..=2 {
        writer
            .write(&mcap::Message {
                channel: channels[0].clone(),
                sequence: time as u32,
                log_time: time,
                publish_time: time,
                data: Cow::Owned(<String as Message>::Codec::serialize(&time.to_string()).unwrap()),
            })
            .unwrap();
    }
    writer.finish().unwrap();
    drop(writer);
    let mut recording = open(file.path());
    let source = Source::from(TopicSource::new(
        "/replay/images",
        TimeProjection::SourceTime,
    ));
    let plan = plan::frame(
        vec![source.clone()],
        vec![(
            Requirement::Include,
            InputSpec {
                source,
                selection: Selection::AtOrBefore {
                    count: NonZeroUsize::new(2).unwrap(),
                },
            },
        )],
        Duration::ZERO,
    );
    assert_eq!(
        input(
            &frames(&finish(&mut recording, &plan, Time::from_nanos(2)))[0],
            0
        )
        .len(),
        2
    );
    assert_eq!(
        recording.decoded_chunks(),
        2,
        "one index scan and one payload load"
    );
    finish(&mut recording, &plan, Time::from_nanos(2));
    assert_eq!(
        recording.decoded_chunks(),
        3,
        "cached index and one grouped payload load"
    );
}
