use std::time::{Duration, Instant};

use color_eyre::Result;
use eframe::egui::Context;
use ros_z::time::Time;
use ros_z_debug::query::{Connection, Cursor, CursorHandle, Frame, FrameObservation, FrameQuery};

use crate::repaint::{ObservationContext, ObservationRepaint, RepaintOnUpdates};

const MAX_WAIT: Duration = Duration::from_millis(200);

pub(super) struct Presentation {
    namespace: String,
    identity: (u64, u64),
    playback: Playback,
    _repaint: ObservationRepaint,
}

impl Presentation {
    pub(super) fn new(context: &impl ObservationContext, query: FrameQuery) -> Result<Self> {
        let backend = context.backend();
        let _runtime = backend.runtime_handle().enter();
        let namespace = backend.namespace();
        let playback = Playback::new(backend.query_connection(), query, &namespace)?;
        let repaint = playback.observation.raw().repaint_on_updates(context);
        Ok(Self {
            namespace,
            identity: backend.presentation_identity(),
            playback,
            _repaint: repaint,
        })
    }

    pub(super) fn is_bound(&self, context: &impl ObservationContext) -> bool {
        self.namespace == context.backend().namespace()
            && self.identity == context.backend().presentation_identity()
    }

    pub(super) fn update(&mut self, context: &impl ObservationContext) -> Result<Option<Frame>> {
        self.playback
            .update(&context.egui_context(), Instant::now())
    }
}

struct Playback {
    timeline: CursorHandle,
    cursor: CursorHandle,
    wait: Wait,
    observation: FrameObservation,
    displayed: Option<(Frame, Instant)>,
    failed: bool,
}

enum Wait {
    Idle,
    Loading(Instant),
    Inputs(Instant),
}

impl Playback {
    fn new(mut connection: Connection, query: FrameQuery, namespace: &str) -> Result<Self> {
        let timeline = connection.cursor;
        connection.cursor = CursorHandle::new(timeline.position().cursor);
        Ok(Self {
            timeline,
            observation: query.observe(&connection, namespace)?,
            cursor: connection.cursor,
            wait: Wait::Idle,
            displayed: None,
            failed: false,
        })
    }

    fn update(&mut self, egui: &Context, now: Instant) -> Result<Option<Frame>> {
        let target = self.timeline.position().cursor;
        if matches!(self.wait, Wait::Idle) {
            self.cursor.set(target);
        }
        let snapshot = match self.observation.snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.wait = Wait::Idle;
                self.failed = true;
                return Err(error.into());
            }
        };
        let Some(frame) = snapshot else {
            if let Cursor::At(time) = target {
                self.loading(time, now, egui);
            }
            return Ok(None);
        };
        let same_since = self
            .displayed
            .as_ref()
            .and_then(|(old, since)| (primary_key(old) == primary_key(&frame)).then_some(*since));
        if target == Cursor::Live {
            if let Some((old, since)) = &self.displayed
                && let (Some(previous), Some(next)) = (old.primary(), frame.primary())
                && !live_ready(
                    (&previous.topic.name, previous.record.time),
                    (&next.topic.name, next.record.time),
                    now.duration_since(*since),
                    egui,
                )
            {
                return Ok(None);
            }
        } else if let Cursor::At(time) = self.cursor.position().cursor
            && !frame.valid_for(time)
            && let Cursor::At(latest) = target
        {
            // Catch-up already spent the wait budget, including for partial frames.
            self.loading(latest, now, egui);
            let displayed_time = self.displayed.as_ref().and_then(|(old, _)| old.time());
            if same_since.is_none() && frame.time() <= displayed_time {
                return Ok(None);
            }
        } else if !self.ready(
            target,
            frame.is_pending() && same_since.is_none(),
            now,
            egui,
        ) {
            return Ok(None);
        }
        if !self.failed
            && self.displayed.as_ref().is_some_and(|(old, _)| {
                old.same_data(&frame) && old.diagnostics() == frame.diagnostics()
            })
        {
            return Ok(None);
        }
        self.failed = false;
        self.displayed = Some((frame.clone(), same_since.unwrap_or(now)));
        Ok(Some(frame))
    }
}

fn primary_key(frame: &Frame) -> Option<(&str, u64, Time)> {
    let sample = frame.primary()?;
    Some((&sample.topic.name, sample.record.id, sample.record.time))
}

fn live_ready(
    (previous_topic, previous): (&str, Time),
    (next_topic, next): (&str, Time),
    elapsed: Duration,
    egui: &Context,
) -> bool {
    if previous_topic != next_topic {
        return true;
    }
    if next < previous {
        // A preferred match can age out even when no new samples arrive.
        egui.request_repaint_after(MAX_WAIT);
        return false;
    }
    // Let bursts settle for at most one display tick without queuing image payloads.
    let interval = next
        .duration_since(previous)
        .min(Duration::from_secs_f32(1.0 / 60.0));
    if elapsed < interval {
        egui.request_repaint_after(interval - elapsed);
        return false;
    }
    true
}

impl Playback {
    fn loading(&mut self, target: Time, now: Instant, egui: &Context) {
        match self.wait {
            Wait::Idle => {
                self.wait = Wait::Loading(now + MAX_WAIT);
                egui.request_repaint_after(MAX_WAIT);
            }
            Wait::Loading(deadline) | Wait::Inputs(deadline)
                if now >= deadline && self.cursor.position().cursor != Cursor::At(target) =>
            {
                // Coalesce ticks without cancelling slow indexing.
                self.cursor.advance(target);
                self.wait = Wait::Loading(now + MAX_WAIT);
                egui.request_repaint_after(MAX_WAIT);
            }
            _ => {}
        }
    }

    fn ready(&mut self, target: Cursor, partial: bool, now: Instant, egui: &Context) -> bool {
        if partial {
            let deadline = match self.wait {
                Wait::Inputs(deadline) => deadline,
                _ => now + MAX_WAIT,
            };
            if now < deadline {
                self.wait = Wait::Inputs(deadline);
                egui.request_repaint_after(deadline - now);
                return false;
            }
        }
        self.wait = Wait::Idle;
        if self.cursor.position().cursor != target {
            self.cursor.set(target);
            self.wait = Wait::Loading(now + MAX_WAIT);
            egui.request_repaint_after(MAX_WAIT);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{backend::RobotBackend, panel::PanelCreationContext};
    use ros_z::Message;
    use ros_z_debug::query::{
        Backend, CursorRange, PlanObservation, PlanSnapshot, RawRecord, TopicInfo, TopicList,
        frame,
        plan::{self, Evaluation, QueryPlan, Sample, State, Value},
        topic,
    };
    use std::sync::Arc;
    use tokio::{runtime::Handle, sync::watch};

    struct Replies(watch::Receiver<Arc<PlanSnapshot>>);

    impl Backend for Replies {
        fn topics(&self) -> TopicList {
            TopicList::new(watch::channel(Default::default()).1)
        }

        fn observe(
            &self,
            cursor: CursorHandle,
            _: QueryPlan,
        ) -> ros_z_debug::Result<PlanObservation> {
            let replies = self.0.clone();
            Ok(PlanObservation::new(
                cursor,
                move || replies.borrow().clone(),
                watch::channel(0).1,
            ))
        }
    }

    fn time(ms: i64) -> Time {
        Time::from_nanos(ms * 1_000_000)
    }

    fn reply(ms: i64, state: State<Value>) -> Arc<PlanSnapshot> {
        Arc::new(PlanSnapshot {
            revision: 0,
            evaluation: Arc::new(Evaluation {
                cursor: time(ms),
                valid_for: CursorRange {
                    start: time(ms),
                    end: Some(time(ms + 1)),
                },
                bounds: None,
                missing: None,
                state,
                dependencies: vec![],
            }),
        })
    }

    fn image(ms: i64, input: State<Vec<Sample>>) -> Arc<PlanSnapshot> {
        let primary = Sample {
            topic: TopicInfo {
                name: "/image".into(),
                type_info: u64::type_info(),
                schema: None,
                error: None,
            },
            record: Arc::new(RawRecord {
                publication: None,
                id: ms as u64,
                time: time(ms),
                source_time: time(ms),
                log_time: None,
                data: Arc::from([]),
            }),
        };
        reply(
            ms,
            State::Ready(Value::Frames(vec![plan::Frame {
                primary,
                inputs: vec![input],
            }])),
        )
    }

    fn playback(cursor: Cursor) -> Result<(Playback, watch::Sender<Arc<PlanSnapshot>>)> {
        let (sender, receiver) = watch::channel(reply(0, State::Pending));
        let connection = Connection {
            backend: Arc::new(Replies(receiver)),
            cursor: CursorHandle::new(cursor),
        };
        let mut query = frame(topic::<u64>("/image").source());
        query.prefer(topic::<u64>("/overlay").exact());
        Ok((Playback::new(connection, query, "/test")?, sender))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn seek_invalidates_panel_binding_but_playback_ticks_do_not() -> Result<()> {
        let context = PanelCreationContext {
            backend: RobotBackend::isolated_for_test(Handle::current(), "/seek".into())
                .await?
                .into(),
            value: None,
            egui_context: Context::default(),
        };
        let timeline = context.backend.query_connection().cursor;
        timeline.set(Cursor::At(time(1)));
        let presentation = Presentation::new(&context, frame(topic::<u64>("image").source()))?;
        timeline.advance(time(2));
        assert!(presentation.is_bound(&context));
        timeline.set(Cursor::At(time(3)));
        assert!(!presentation.is_bound(&context));
        Ok(())
    }

    #[test]
    fn sustained_slow_replay_displays_completed_frames_without_cancelling() -> Result<()> {
        slow_replay(State::Ready(vec![]))
    }

    #[test]
    fn sustained_slow_replay_displays_partial_frames_after_catch_up() -> Result<()> {
        slow_replay(State::Pending)
    }

    fn slow_replay(input: State<Vec<Sample>>) -> Result<()> {
        let (mut playback, replies) = playback(Cursor::At(time(0)))?;
        let egui = Context::default();
        let start = Instant::now();
        let mut requested = 0;
        let mut displayed = Vec::new();
        for ms in (0..=1200).step_by(100) {
            playback.timeline.advance(time(ms));
            if ms > 0 && ms % 300 == 0 {
                replies.send_replace(image(requested, input.clone()));
            } else {
                replies.send_replace(reply(requested, State::Pending));
            }
            if let Some(frame) = playback.update(&egui, start + Duration::from_millis(ms as u64))? {
                assert_eq!(frame.is_pending(), matches!(input, State::Pending));
                displayed.push(frame.time());
            }
            if ms % 300 == 0 {
                let position = playback.cursor.position();
                assert_eq!(position.revision, 0);
                let Cursor::At(next) = position.cursor else {
                    panic!("expected replay")
                };
                requested = next.as_nanos() / 1_000_000;
            }
        }
        assert_eq!(displayed, [0, 200, 600, 800].map(|ms| Some(time(ms))));
        Ok(())
    }

    #[test]
    fn replay_bounds_partial_inputs_and_delivers_late_updates() -> Result<()> {
        let (mut playback, replies) = playback(Cursor::At(time(2)))?;
        let egui = Context::default();
        let start = Instant::now();
        replies.send_replace(image(2, State::Pending));
        assert!(playback.update(&egui, start)?.is_none());
        let now = start + MAX_WAIT;
        assert!(
            playback
                .update(&egui, now)?
                .is_some_and(|frame| frame.is_pending())
        );
        replies.send_replace(image(2, State::Ready(vec![])));
        assert!(
            playback
                .update(&egui, now)?
                .is_some_and(|frame| !frame.is_pending())
        );
        Ok(())
    }

    #[test]
    fn late_input_preserves_pacing_and_recovery_redelivers_identical_data() -> Result<()> {
        let (mut playback, replies) = playback(Cursor::Live)?;
        let egui = Context::default();
        let start = Instant::now();
        replies.send_replace(image(10, State::Pending));
        assert!(playback.update(&egui, start)?.is_some());
        replies.send_replace(image(10, State::Ready(vec![])));
        assert!(
            playback
                .update(&egui, start + Duration::from_millis(9))?
                .is_some()
        );
        let now = start + Duration::from_millis(10);
        let next = image(20, State::Ready(vec![]));
        replies.send_replace(next.clone());
        assert_eq!(
            playback.update(&egui, now)?.and_then(|frame| frame.time()),
            Some(time(20))
        );
        assert!(playback.update(&egui, now)?.is_none());
        replies.send_replace(reply(20, State::Failed("offline".into())));
        assert!(playback.update(&egui, now).is_err());
        replies.send_replace(next);
        assert!(playback.update(&egui, now)?.is_some());
        assert!(playback.update(&egui, now)?.is_none());
        Ok(())
    }

    #[test]
    fn older_preferred_frame_schedules_retry_and_never_rewinds() -> Result<()> {
        let (mut playback, replies) = playback(Cursor::Live)?;
        let egui = Context::default();
        let now = Instant::now();
        replies.send_replace(image(20, State::Ready(vec![])));
        assert!(playback.update(&egui, now)?.is_some());
        let (delays, delay) = std::sync::mpsc::channel();
        egui.set_repaint_observer(move |request| {
            let _ = delays.send(request.delay);
        });
        replies.send_replace(image(10, State::Ready(vec![])));
        assert!(playback.update(&egui, now)?.is_none());
        assert_eq!(delay.try_recv()?, MAX_WAIT);
        replies.send_replace(image(30, State::Ready(vec![])));
        assert_eq!(
            playback
                .update(&egui, now + MAX_WAIT)?
                .and_then(|frame| frame.time()),
            Some(time(30))
        );
        Ok(())
    }

    #[test]
    fn live_allows_late_inputs_and_older_fallback_but_never_rewinds_a_source() {
        let egui = Context::default();
        let previous = ("image", Time::from_nanos(20_000_000));
        let ready = |topic, nanos, elapsed| {
            live_ready(previous, (topic, Time::from_nanos(nanos)), elapsed, &egui)
        };
        assert!(!ready("image", 1, MAX_WAIT));
        assert!(ready("fallback", 1, Duration::ZERO));
        assert!(ready("image", 20_000_000, Duration::ZERO));
        assert!(!ready("image", 30_000_000, Duration::ZERO));
        assert!(ready("image", 30_000_000, Duration::from_millis(10)));
    }
}
