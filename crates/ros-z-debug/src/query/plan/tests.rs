use super::*;
use crate::query::SourceCoverage;
use ros_z::Message;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Times(Vec<Time>);

impl TimeIndex for Times {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn time(&self, index: usize) -> Time {
        self.0[index]
    }
}

fn times(values: &[i64]) -> Times {
    Times(values.iter().copied().map(Time::from_nanos).collect())
}

fn select_indices(
    index: &dyn TimeIndex,
    at: Time,
    selection: &Selection,
    limit: usize,
) -> (Vec<usize>, bool) {
    let (slots, truncated) = super::select_indices(index, at, selection, limit);
    (slots.collect(), truncated)
}

fn source(name: &str) -> Source {
    TopicSource::new(name, TimeProjection::SourceTime).into()
}

fn exact_input(name: &str) -> InputSpec {
    InputSpec {
        source: source(name),
        selection: Selection::Exact,
    }
}

fn record(time: i64, data: Arc<[u8]>) -> Arc<RawRecord> {
    Arc::new(RawRecord {
        publication: None,
        id: 0,
        time: Time::from_nanos(time),
        source_time: Time::from_nanos(time),
        log_time: None,
        data,
    })
}

fn views(plan: &QueryPlan, data: &[(&str, &[i64])]) -> Vec<SourceState> {
    plan.sources()
        .unwrap()
        .iter()
        .map(|source| {
            if source.topic == "/pending" {
                return SourceState::Pending;
            }
            if source.topic == "/failed" {
                return SourceState::Failed("invalid projection".into());
            }
            let Some((_, records)) = data.iter().find(|(topic, _)| *topic == source.topic) else {
                return SourceState::Absent;
            };
            SourceState::Ready(SourceView {
                topic: TopicInfo {
                    name: source.topic.clone(),
                    type_info: u64::type_info(),
                    schema: None,
                    error: None,
                },
                index: Arc::new(times(records)),
                coverage: Coverage {
                    source: SourceCoverage::Complete,
                    truncated: false,
                },
                diagnostics: vec![],
            })
        })
        .collect()
}

fn evaluate(plan: &QueryPlan, data: &[(&str, &[i64])], cursor: i64) -> Evaluation {
    evaluate_at(plan, data, cursor, false)
}

fn evaluate_at(plan: &QueryPlan, data: &[(&str, &[i64])], cursor: i64, live: bool) -> Evaluation {
    let views = views(plan, data);
    let mut loads = BTreeSet::new();
    let load = |source: usize, slot: usize| {
        assert!(loads.insert((source, slot)), "duplicate load");
        let SourceState::Ready(view) = &views[source] else {
            panic!("unready load")
        };
        Ok(Arc::new(RawRecord {
            publication: None,
            id: slot as u64,
            time: view.index.time(slot),
            source_time: Time::from_nanos(1000),
            log_time: None,
            data: Arc::from([]),
        }))
    };
    let at = Time::from_nanos(cursor);
    if live {
        plan.evaluate_live(at, &views, load)
    } else {
        plan.evaluate(at, &views, load)
    }
    .unwrap()
}

fn selected(result: &Evaluation) -> &Frame {
    let State::Ready(Value::Frames(frames)) = &result.state else {
        panic!("expected frames, got {:?}", result.state);
    };
    assert_eq!(frames.len(), 1);
    &frames[0]
}

#[test]
fn live_future_primary_becomes_eligible_at_its_timestamp() {
    let plan = frame(
        vec![source("/a"), source("/b")],
        vec![],
        Duration::from_nanos(5),
    );
    let data: &[(&str, &[i64])] = &[("/a", &[2, 12]), ("/b", &[10])];
    let result = evaluate_at(&plan, data, 10, true);
    assert_eq!(selected(&result).primary.topic.name, "/b");
    assert_eq!(result.valid_for.end, Some(Time::from_nanos(12)));
    let ready = evaluate_at(&plan, data, 12, true);
    assert_eq!(selected(&ready).primary.record.time, Time::from_nanos(12));
}

#[test]
fn input_only_frame_uses_the_newest_attached_timestamp_at_the_cursor() {
    let inputs = ["/trace", "/layout"].map(|name| {
        (
            Requirement::Include,
            InputSpec {
                source: source(name),
                selection: Selection::latest(),
            },
        )
    });
    let plan = frame(vec![], inputs.into(), Duration::ZERO);
    assert!(plan.validate().is_err());
    assert!(
        frame(vec![], vec![], Duration::ZERO)
            .fallback_to_inputs()
            .validate()
            .is_err()
    );

    let plan = plan.fallback_to_inputs();
    let data: &[(&str, &[i64])] = &[("/trace", &[10, 14]), ("/layout", &[12])];
    for live in [false, true] {
        let mut result = evaluate_at(&plan, data, 13, live);
        let winner = selected(&result);
        assert_eq!(winner.primary.record.time, Time::from_nanos(12));
        let State::Ready(trace) = &winner.inputs[0] else {
            panic!("missing trace")
        };
        assert_eq!(trace[0].record.time, Time::from_nanos(10));
        let catalog = [trace[0].topic.clone(), winner.primary.topic.clone()];
        plan.validate_result(&mut result, &catalog).unwrap();
    }
}

#[test]
fn fallback_skips_history_that_cannot_beat_the_winner() {
    let plan = frame(
        vec![],
        vec![
            (Requirement::Require, exact_input("/winner")),
            (Requirement::Include, exact_input("/history")),
        ],
        Duration::ZERO,
    )
    .fallback_to_inputs();
    let mut history = vec![9; MAX_CANDIDATES];
    history.push(11);
    let result = evaluate(&plan, &[("/winner", &[10]), ("/history", &history)], 11);
    assert_eq!(selected(&result).primary.topic.name, "/winner");
    assert_eq!(result.missing.unwrap().time, Time::from_nanos(11));
}

#[test]
fn map_fallback_uses_newest_input_when_primary_is_absent_or_stalled() {
    let plan = frame(
        vec![source("/localization")],
        vec![
            (
                Requirement::Include,
                InputSpec {
                    source: source("/dimensions"),
                    selection: Selection::latest(),
                },
            ),
            (Requirement::Include, exact_input("/heatmap")),
        ],
        Duration::from_nanos(5),
    )
    .fallback_to_inputs();
    let data: &[(&str, &[i64])] = &[
        ("/dimensions", &[0]),
        ("/heatmap", &[10, 30]),
        ("/localization", &[1]),
    ];
    for (live, data) in [(true, data), (false, &data[..2])] {
        let mut result = evaluate_at(&plan, data, 20, live);
        assert_eq!(selected(&result).primary.topic.name, "/heatmap");
        assert_eq!(selected(&result).primary.record.time, Time::from_nanos(10));
        assert_eq!(result.valid_for.end, Some(Time::from_nanos(30)));
        assert_eq!(result.bounds, Some((Time::zero(), Time::from_nanos(30))));
        let catalog: Vec<_> = views(&plan, data)
            .into_iter()
            .filter_map(|view| match view {
                SourceState::Ready(view) => Some(view.topic),
                _ => None,
            })
            .collect();
        plan.validate_result(&mut result, &catalog).unwrap();
    }
    assert_eq!(
        selected(&evaluate(&plan, data, 20)).primary.topic.name,
        "/localization"
    );
    let required = frame(
        vec![source("/missing")],
        vec![
            (Requirement::Include, exact_input("/heatmap")),
            (Requirement::Require, exact_input("/dimensions")),
        ],
        Duration::ZERO,
    )
    .fallback_to_inputs();
    assert_eq!(
        selected(&evaluate(&required, data, 20)).primary.record.time,
        Time::zero()
    );
}

#[test]
fn input_order_does_not_starve_required_or_single_rows_and_trails_share_the_rest() {
    let window = |name| {
        (
            Requirement::Include,
            InputSpec {
                source: source(name),
                selection: Selection::Window {
                    before: Duration::MAX,
                    after: Duration::ZERO,
                },
            },
        )
    };
    let mut inputs = vec![
        window("/a"),
        window("/b"),
        window("/short"),
        (Requirement::Prefer, exact_input("/single")),
        (Requirement::Require, exact_input("/required")),
    ];
    let history = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    let data: &[(&str, &[i64])] = &[
        ("/image", &[10]),
        ("/a", &history),
        ("/b", &history),
        ("/short", &[9]),
        ("/single", &[10]),
        ("/required", &[10]),
    ];
    for _ in 0..inputs.len() {
        for limit in [2, 3, 10] {
            let plan = frame(vec![source("/image")], inputs.clone(), Duration::ZERO)
                .with_max_rows(NonZeroUsize::new(limit).unwrap());
            let result = evaluate(&plan, data, 10);
            for ((_, spec), state) in inputs.iter().zip(&selected(&result).inputs) {
                let name = &spec.source.0[0].topic;
                let expected = match name.as_str() {
                    "/required" => 1,
                    "/single" if limit >= 3 => 1,
                    "/short" if limit == 10 => 1,
                    _ if limit == 10 => 3,
                    _ => 0,
                };
                match state {
                    State::Ready(records) => {
                        assert_eq!(records.len(), expected);
                        assert!(records.iter().all(|sample| sample.topic.name == *name));
                    }
                    State::Failed(error) if error.contains("record limit") => {
                        assert_eq!(expected, 0)
                    }
                    _ => panic!("unexpected input {state:?}"),
                }
            }
        }
        inputs.rotate_left(1);
    }
}

#[test]
fn required_input_cannot_exceed_cumulative_payload_limit() {
    let plan = frame(
        vec![source("/image")],
        vec![(Requirement::Require, exact_input("/pose"))],
        Duration::ZERO,
    );
    let views = views(&plan, &[("/image", &[10]), ("/pose", &[10])]);
    let data: Arc<[u8]> = Arc::from(vec![0; MAX_PAYLOAD_BYTES as usize / 2 + 1]);
    let result = plan
        .evaluate(Time::from_nanos(10), &views, |_, _| {
            Ok(record(10, data.clone()))
        })
        .unwrap();
    assert!(matches!(result.state, State::Failed(error) if error.contains("payload exceeds")));
}

#[test]
fn remote_rejects_duplicate_dependencies_and_invalid_missing_diagnostics() {
    let plan = frame(
        vec![source("/image")],
        vec![
            (Requirement::Require, exact_input("/pose")),
            (Requirement::Prefer, exact_input("/objects")),
        ],
        Duration::ZERO,
    );
    let mut result = evaluate(&plan, &[("/image", &[10]), ("/pose", &[5])], 10);
    plan.validate_result(&mut result, &[]).unwrap();
    for indices in [vec![], vec![0, 0], vec![1], vec![2]] {
        let mut bad = result.clone();
        bad.missing.as_mut().unwrap().inputs = indices;
        assert!(plan.validate_result(&mut bad, &[]).is_err());
    }
    result.dependencies[1] = result.dependencies[0].clone();
    assert!(plan.validate_result(&mut result, &[]).is_err());
}

#[test]
fn live_scores_distinct_preferences_and_expires_matches_on_stall() {
    use Requirement::*;
    let plan = frame(
        vec![source("/image")],
        vec![
            (Prefer, exact_input("/a")),
            (Prefer, exact_input("/a")),
            (Prefer, exact_input("/b")),
            (Prefer, exact_input("/c")),
            (Include, exact_input("/d")),
            (Prefer, exact_input("/pending")),
            (Prefer, exact_input("/failed")),
            (Prefer, exact_input("/absent")),
        ],
        Duration::from_nanos(10),
    );
    let data: &[(&str, &[i64])] = &[
        ("/image", &[10, 20, 20, 30]),
        ("/a", &[10, 30]),
        ("/b", &[10, 20]),
        ("/c", &[10, 20]),
        ("/d", &[30]),
    ];
    let result = evaluate_at(&plan, data, 30, true);
    let winner = selected(&result);
    assert_eq!(winner.primary.record.id, 2);
    assert!(matches!(winner.inputs[5], State::Pending));
    assert!(matches!(winner.inputs[6], State::Failed(_)));
    assert!(!result.valid_for.contains(Time::from_nanos(31)));
    for (at, live) in [(31, true), (50, true), (30, false)] {
        assert_eq!(
            selected(&evaluate_at(&plan, data, at, live))
                .primary
                .record
                .id,
            3
        );
    }
}

#[test]
fn ordered_primaries_handle_stalls_pending_replay_and_failures() {
    let data: &[(&str, &[i64])] = &[("/a", &[10]), ("/b", &[20])];
    for (at, live, expected) in [
        (20, true, "/a"),
        (21, true, "/b"),
        (40, true, "/b"),
        (40, false, "/a"),
    ] {
        let query = frame(
            vec![source("/a"), source("/b")],
            vec![],
            Duration::from_nanos(10),
        );
        assert_eq!(
            selected(&evaluate_at(&query, data, at, live))
                .primary
                .topic
                .name,
            expected
        );
    }
    let query = frame(
        vec![source("/pending"), source("/failed"), source("/b")],
        vec![],
        Duration::ZERO,
    );
    assert!(matches!(evaluate(&query, data, 20).state, State::Pending));
    let result = evaluate_at(&query, data, 20, true);
    assert_eq!(selected(&result).primary.topic.name, "/b");
    assert!(matches!(
        result.dependencies[1].resolution,
        State::Failed(_)
    ));
}

#[test]
fn replay_fallback_checks_hard_inputs_and_remote_result() {
    let query = frame(
        vec![source("/a"), source("/b")],
        vec![
            (Requirement::Include, exact_input("/absent")),
            (Requirement::Require, exact_input("/pose")),
        ],
        Duration::ZERO,
    );
    let data: &[(&str, &[i64])] = &[("/a", &[10, 40]), ("/b", &[20, 30]), ("/pose", &[20, 40])];
    let mut result = evaluate(&query, data, 35);
    assert_eq!(selected(&result).primary.record.time, Time::from_nanos(20));
    assert_eq!(result.missing.as_ref().unwrap().inputs, [1]);
    assert_eq!(result.valid_for.end, Some(Time::from_nanos(40)));
    let catalog = TopicSnapshot {
        topics: views(&query, data)
            .into_iter()
            .filter_map(|view| match view {
                SourceState::Ready(view) => Some(view.topic),
                _ => None,
            })
            .collect(),
        ..Default::default()
    };
    assert_eq!(
        query.active_sources(&catalog).unwrap(),
        [true, true, false, true]
    );
    query.validate_result(&mut result, &catalog.topics).unwrap();
    if let State::Ready(Value::Frames(frames)) = &mut result.state {
        frames[0].inputs[1] = State::Ready(vec![]);
    }
    assert!(query.validate_result(&mut result, &catalog.topics).is_err());
}

#[test]
fn bounded_neighbors_are_strict_and_nearest_breaks_ties_toward_past() {
    let index = times(&[10, 10, 20, 20]);
    let max_age = Duration::from_nanos(10);
    for (selection, at, expected) in [
        (Selection::BeforeWithin { max_age }, 20, Some(1)),
        (Selection::BeforeWithin { max_age }, 31, None),
        (Selection::AfterWithin { max_age }, 10, Some(3)),
        (Selection::AfterWithin { max_age }, 20, None),
        (Selection::Nearest { max_age }, 15, Some(1)),
        (Selection::Nearest { max_age }, 16, Some(3)),
        (Selection::Nearest { max_age }, 31, None),
    ] {
        let (slots, _) = select_indices(&index, Time::from_nanos(at), &selection, 1);
        assert_eq!(slots, expected.as_slice());
    }
}

#[test]
fn batch_loads_unique_locations_in_frame_priority_order() {
    let plan = frame(
        vec![source("/image")],
        vec![
            (Requirement::Include, exact_input("/overlay")),
            (Requirement::Require, exact_input("/pose")),
            (Requirement::Prefer, exact_input("/pose")),
        ],
        Duration::ZERO,
    );
    let views = views(
        &plan,
        &[("/image", &[10]), ("/overlay", &[10]), ("/pose", &[10])],
    );
    let result = plan
        .evaluate_batched(Time::from_nanos(10), &views, |locations| {
            assert_eq!(locations, [(0, 0), (2, 0), (1, 0)]);
            vec![Ok(record(10, Arc::from([]))); 3]
        })
        .unwrap();
    assert_eq!(selected(&result).inputs.len(), 3);
}

#[test]
fn frame_loads_only_winning_locations_and_enforces_row_budget() {
    let query = frame(
        vec![source("/image")],
        vec![
            (Requirement::Require, exact_input("/pose")),
            (Requirement::Prefer, exact_input("/overlay")),
        ],
        Duration::from_nanos(20),
    );
    let data: &[(&str, &[i64])] = &[
        ("/image", &[10, 20, 30]),
        ("/pose", &[10, 20]),
        ("/overlay", &[10]),
    ];
    let views = views(&query, data);
    let result = query
        .evaluate_live(Time::from_nanos(30), &views, |source, slot| {
            assert_eq!(slot, 0, "loaded a losing candidate");
            if source == 1 {
                return Err(query_error("read failed"));
            }
            Ok(record(10, Arc::from([])))
        })
        .unwrap();
    assert!(matches!(result.state, State::Failed(error) if error.contains("read failed")));
    let limited = query.with_max_rows(NonZeroUsize::MIN);
    assert!(
        matches!(evaluate(&limited, data, 30).state, State::Failed(error) if error.contains("record limit"))
    );
}

#[test]
fn incompatible_overlay_timestamps_do_not_select_older_images() {
    let images = source("/images");
    let data: &[(&str, &[i64])] = &[("/images", &[10, 20]), ("/overlay", &[10])];
    for (expected, selected) in [(u32::type_info(), 20), (u64::type_info(), 10)] {
        let mut overlay = TopicSource::new("/overlay", TimeProjection::SourceTime);
        overlay.expected_type = Some(expected);
        let overlay = Source::from(overlay);
        let plan = frame(
            vec![images.clone()],
            vec![(
                Requirement::Prefer,
                InputSpec {
                    source: overlay,
                    selection: Selection::Exact,
                },
            )],
            Duration::from_nanos(10),
        );
        let mut result = evaluate_at(&plan, data, 20, true);
        let State::Ready(Value::Frames(frames)) = &mut result.state else {
            panic!("frames")
        };
        assert_eq!(frames[0].primary.record.time, Time::from_nanos(selected));
        if selected == 20 {
            assert!(
                matches!(&frames[0].inputs[0], State::Failed(error) if error.contains("schema"))
            );
            let mut invalid = frames[0].primary.clone();
            invalid.topic.name = "/overlay".into();
            frames[0].inputs[0] = State::Ready(vec![invalid]);
            let catalog = views(&plan, data)
                .into_iter()
                .filter_map(|view| match view {
                    SourceState::Ready(view) => Some(view.topic),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert!(plan.validate_result(&mut result, &catalog).is_err());
        } else {
            assert!(matches!(&frames[0].inputs[0], State::Ready(records) if records.len() == 1));
        }
    }
}

#[test]
fn selectors_share_boundary_and_duplicate_rules() {
    let index = times(&[10, 10, 20, 20]);
    let at = Time::from_nanos(10);
    assert!(
        select_indices(&times(&[]), at, &Selection::latest(), 10)
            .0
            .is_empty()
    );
    for selection in [
        Selection::latest(),
        Selection::Exact,
        Selection::Bracket {
            max_gap: Duration::ZERO,
        },
    ] {
        assert_eq!(select_indices(&index, at, &selection, 10).0, [1]);
    }
    let window = Selection::Window {
        before: Duration::ZERO,
        after: Duration::ZERO,
    };
    assert_eq!(select_indices(&index, at, &window, 10).0, [0, 1]);
    assert_eq!(select_indices(&index, at, &window, 1), (vec![1], true));
    let after = Selection::After {
        count: NonZeroUsize::MIN,
    };
    assert_eq!(select_indices(&index, at, &after, 10).0, [2]);
    for (gap, expected) in [(10, vec![1, 3]), (9, vec![])] {
        let bracket = Selection::Bracket {
            max_gap: Duration::from_nanos(gap),
        };
        assert_eq!(
            select_indices(&index, Time::from_nanos(15), &bracket, 10).0,
            expected
        );
    }
}

#[test]
fn first_present_uses_catalog_presence_even_when_empty_pending_or_failed() {
    let data: &[(&str, &[i64])] = &[("/empty", &[]), ("/fallback", &[10])];
    for name in ["/absent", "/empty", "/pending", "/failed"] {
        let group = Source::first_present(
            [name, "/fallback"].map(|topic| TopicSource::new(topic, TimeProjection::SourceTime)),
        );
        let plan = select(group, Selection::latest());
        let result = evaluate(&plan, data, 20);
        assert!(match name {
            "/absent" =>
                matches!(result.state, State::Ready(Value::Records(records)) if records.len()==1),
            "/empty" =>
                matches!(result.state, State::Ready(Value::Records(records)) if records.is_empty()),
            "/pending" => matches!(result.state, State::Pending),
            _ => matches!(result.state, State::Failed(_)),
        });
    }
}

#[test]
fn plan_limits_and_primary_bounds_are_preserved() {
    assert!(frame(vec![], vec![], Duration::ZERO).validate().is_err());
    let group = Source::first_present(vec![TopicSource::new("/a", TimeProjection::SourceTime); 32]);
    assert!(
        frame(vec![group; 4], vec![], Duration::ZERO)
            .validate()
            .is_err()
    );
    let query = frame(
        vec![source("/a"), source("/b")],
        vec![(Requirement::Include, exact_input("/overlay"))],
        Duration::ZERO,
    );
    let data: &[(&str, &[i64])] = &[("/a", &[10, 20]), ("/b", &[5, 15]), ("/overlay", &[1, 50])];
    assert_eq!(
        evaluate(&query, data, 12).bounds,
        Some((Time::from_nanos(5), Time::from_nanos(20)))
    );
    assert!(
        query
            .with_max_rows(NonZeroUsize::new(MAX_ROWS + 1).unwrap())
            .validate()
            .is_err()
    );
}

#[test]
fn required_bracket_filters_before_live_scoring_and_replay_selection() {
    let query = frame(
        vec![source("/image")],
        vec![
            (Requirement::Prefer, exact_input("/objects")),
            (
                Requirement::Require,
                InputSpec {
                    source: source("/camera"),
                    selection: Selection::Bracket {
                        max_gap: Duration::from_nanos(6),
                    },
                },
            ),
        ],
        Duration::from_nanos(10),
    );
    let data: &[(&str, &[i64])] = &[
        ("/image", &[20, 28, 30]),
        ("/objects", &[20, 28]),
        ("/camera", &[15, 21, 31]),
    ];
    for live in [true, false] {
        let result = evaluate_at(&query, data, 30, live);
        let winner = selected(&result);
        assert_eq!(winner.primary.record.time, Time::from_nanos(20));
        assert!(matches!(&winner.inputs[1], State::Ready(records) if records.len()==2));
    }
    assert!(
        matches!(evaluate_at(&query, data, 31, true).state, State::Ready(Value::Frames(frames)) if frames.is_empty())
    );
}

#[test]
fn validity_ranges_preserve_real_plan_results_and_missing_input_diagnostics() {
    let max = i64::MAX;
    let primary = [0, 10, 10, 20, 30, max];
    let detections = [0, 10, 20, max];
    let camera = [0, 10, 30, max];
    let data: [(&str, &[i64]); 3] = [
        ("/primary", &primary),
        ("/detections", &detections),
        ("/camera", &camera),
    ];
    let inputs = vec![
        exact_input("/detections"),
        InputSpec {
            source: source("/camera"),
            selection: Selection::Bracket {
                max_gap: Duration::from_nanos(20),
            },
        },
    ];
    let mut selections = vec![
        Selection::Nearest {
            max_age: Duration::from_nanos(10),
        },
        Selection::BeforeWithin {
            max_age: Duration::from_nanos(10),
        },
        Selection::AfterWithin {
            max_age: Duration::from_nanos(10),
        },
        Selection::AtOrBefore {
            count: NonZeroUsize::new(2).unwrap(),
        },
        Selection::After {
            count: NonZeroUsize::new(2).unwrap(),
        },
        Selection::Exact,
        Selection::Bracket {
            max_gap: Duration::from_nanos(20),
        },
    ];
    for before in [Duration::ZERO, Duration::from_nanos(3), Duration::MAX] {
        for after in [Duration::ZERO, Duration::from_nanos(7), Duration::MAX] {
            selections.push(Selection::Window { before, after });
        }
    }
    let cursors: Vec<_> = (0..42).chain([max - 1, max]).collect();
    let query = frame(
        vec![source("/primary")],
        inputs
            .into_iter()
            .map(|spec| (Requirement::Require, spec))
            .collect(),
        Duration::from_nanos(10),
    );
    let queries = selections
        .into_iter()
        .map(|selection| (select(source("/primary"), selection), false))
        .chain([(query.clone(), true), (query, false)]);
    for (query, live) in queries {
        for &at in &cursors {
            let result = evaluate_at(&query, &data, at, live);
            assert!(result.valid_for.contains(Time::from_nanos(at)));
            for &other in &cursors {
                if result.valid_for.contains(Time::from_nanos(other)) {
                    let other = evaluate_at(&query, &data, other, live);
                    assert_eq!(
                        serde_json::to_value(&result.state).unwrap(),
                        serde_json::to_value(&other.state).unwrap()
                    );
                    assert_eq!(result.missing, other.missing);
                }
            }
        }
    }
}

#[test]
fn scalar_result_validation_rejects_multiple_records_and_frames() {
    for query in [
        select(source("/primary"), Selection::latest()),
        frame(vec![source("/primary")], vec![], Duration::ZERO),
    ] {
        let mut result = evaluate(&query, &[("/primary", &[10])], 10);
        let catalog = match &mut result.state {
            State::Ready(Value::Records(records)) => {
                records.push(records[0].clone());
                vec![records[0].topic.clone()]
            }
            State::Ready(Value::Frames(frames)) => {
                frames.push(frames[0].clone());
                vec![frames[0].primary.topic.clone()]
            }
            _ => panic!("expected scalar result"),
        };
        assert!(query.validate_result(&mut result, &catalog).is_err());
    }
}

#[test]
fn missing_matches_cannot_scan_unbounded_history() {
    let query = frame(
        vec![source("/primary")],
        vec![(Requirement::Require, exact_input("/input"))],
        Duration::ZERO,
    );
    let mut views = views(&query, &[("/primary", &[]), ("/input", &[i64::MAX])]);

    struct SharedCounting(AtomicUsize);

    impl TimeIndex for SharedCounting {
        fn len(&self) -> usize {
            MAX_CANDIDATES * 2
        }

        fn time(&self, slot: usize) -> Time {
            self.0.fetch_add(1, Ordering::Relaxed);
            Time::from_nanos(slot as i64)
        }
    }
    let index = Arc::new(SharedCounting(AtomicUsize::new(0)));
    let SourceState::Ready(primary) = &mut views[0] else {
        panic!("primary")
    };
    primary.index = index.clone();
    let result = query
        .evaluate(Time::from_nanos(i64::MAX), &views, |_, _| {
            panic!("loaded a rejected candidate")
        })
        .unwrap();
    assert!(matches!(result.state, State::Failed(error) if error.contains("candidate work limit")));
    assert!(index.0.load(Ordering::Relaxed) < MAX_CANDIDATES + 100);
    let SourceState::Ready(input) = &mut views[1] else {
        panic!("input")
    };
    input.index = Arc::new(times(&[]));
    index.0.store(0, Ordering::Relaxed);
    let result = query
        .evaluate(Time::from_nanos(i64::MAX), &views, |_, _| {
            panic!("unmatched")
        })
        .unwrap();
    assert!(matches!(result.state, State::Ready(Value::Frames(frames)) if frames.is_empty()));
    assert_eq!(result.missing.unwrap().inputs, [0]);
    assert!(index.0.load(Ordering::Relaxed) < 100);
}

#[test]
fn required_inputs_report_the_first_rejected_candidate() {
    let query = frame(
        vec![source("/images")],
        vec![
            (Requirement::Require, exact_input("/detections")),
            (Requirement::Require, exact_input("/camera")),
        ],
        Duration::ZERO,
    );
    let result = evaluate(
        &query,
        &[
            ("/images", &[10, 20, 30]),
            ("/detections", &[10, 20, 20]),
            ("/camera", &[20]),
        ],
        30,
    );
    assert_eq!(
        result.missing,
        Some(MissingMatches {
            time: Time::from_nanos(30),
            inputs: vec![0, 1]
        })
    );
    let State::Ready(Value::Frames(frames)) = result.state else {
        panic!("frames")
    };
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].primary.record.time, Time::from_nanos(20));
    assert!(matches!(&frames[0].inputs[0],State::Ready(records) if records[0].record.id==2));
}
