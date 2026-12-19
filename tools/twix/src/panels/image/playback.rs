use super::RenderedImageCache;
use eframe::egui::Context;
use ros_z::time::Time;
use ros_z_debug::query::{
    Cursor, CursorHandle, CursorPosition,
    plan::{Frame, State},
};
use std::time::{Duration, Instant};

pub(super) const MAX_LAG: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(super) struct Replay {
    revision: u64,
    wait: Wait,
}

#[derive(Default)]
enum Wait {
    #[default]
    Idle,
    Loading(Instant),
    CatchingUp,
    Inputs(Instant),
}

impl Replay {
    pub fn select(
        &mut self,
        cursor: &CursorHandle,
        target: CursorPosition,
        now: Instant,
        cache: &RenderedImageCache,
        context: &Context,
        read: impl FnOnce() -> State<Option<Frame>>,
    ) -> State<Option<Frame>> {
        if self.revision != target.revision || matches!(self.wait, Wait::Idle) {
            cursor.set(target.cursor);
            self.revision = target.revision;
            self.wait = Wait::Idle;
        }
        let state = read();
        if matches!(state, State::Pending) {
            // Queue one catch-up without cancelling slow indexing or chasing every tick.
            match self.wait {
                Wait::Idle => {
                    self.wait = Wait::Loading(now + MAX_LAG);
                    context.request_repaint_after(MAX_LAG);
                }
                Wait::Loading(deadline) | Wait::Inputs(deadline)
                    if now >= deadline && target.cursor != cursor.position().cursor =>
                {
                    if let Cursor::At(time) = target.cursor {
                        cursor.advance(time);
                        self.wait = Wait::CatchingUp;
                    }
                }
                _ => {}
            }
            return State::Pending;
        }
        if let State::Ready(Some(frame)) = &state
            && frame
                .inputs
                .iter()
                .any(|input| matches!(input, State::Pending))
        {
            let deadline = match self.wait {
                Wait::Inputs(deadline) => deadline,
                _ => now + MAX_LAG,
            };
            if now < deadline
                && !cache.is_displayed(&frame.primary)
                && !cache.failed(&frame.primary)
            {
                self.wait = Wait::Inputs(deadline);
                context.request_repaint_after(deadline - now);
                return State::Pending;
            }
        }
        // Consume this reply before the worker can replace it with the next Pending.
        self.wait = if cursor.position().cursor == target.cursor {
            Wait::Idle
        } else {
            context.request_repaint_after(MAX_LAG);
            Wait::Loading(now + MAX_LAG)
        };
        cursor.set(target.cursor);
        state
    }
}

#[derive(Default)]
pub(super) struct LiveClock {
    previous: Option<(Instant, Time)>,
    latest_since: Option<(Time, Instant)>,
}

impl LiveClock {
    pub fn skip_to(&mut self, now: Instant, time: Time) {
        self.previous = Some((now, time));
    }

    pub fn advance(&mut self, now: Instant, latest: Time, watermark: Option<Time>) -> Time {
        let stalled = match self.latest_since {
            Some((time, since)) if time == latest => now.duration_since(since) >= MAX_LAG,
            _ => {
                self.latest_since = Some((latest, now));
                false
            }
        };
        let floor = latest.saturating_sub(MAX_LAG);
        let target = watermark.unwrap_or(latest).clamp(floor, latest);
        let time = match self.previous {
            Some((then, previous)) if watermark.is_some() && !stalled => previous
                .saturating_add(now.duration_since(then))
                .clamp(floor, target)
                .max(previous),
            Some((_, previous)) => latest.max(previous),
            None => target,
        };
        self.skip_to(now, time);
        time
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::raw_sample;
    use super::*;

    #[test]
    fn replay_holds_partial_frame_until_completion_timeout_or_seek() {
        let at = Time::from_nanos;
        let timeline = CursorHandle::new(Cursor::At(at(1)));
        let cursor = CursorHandle::new(timeline.position().cursor);
        let mut replay = Replay::default();
        let cache = RenderedImageCache::default();
        let context = Context::default();
        let start = Instant::now();
        let mut select = |ms, input: Option<State<_>>| match replay.select(
            &cursor,
            timeline.position(),
            start + Duration::from_millis(ms),
            &cache,
            &context,
            || {
                let Some(input) = input else {
                    return State::Pending;
                };
                let Cursor::At(time) = cursor.position().cursor else {
                    panic!()
                };
                let id = time.as_nanos();
                State::Ready(Some(Frame {
                    primary: raw_sample("/image", id as u64, id, id, &7u64),
                    inputs: vec![input],
                }))
            },
        ) {
            State::Ready(Some(frame)) => Some((
                frame.primary.record.id,
                matches!(frame.inputs[0], State::Ready(_)),
            )),
            State::Pending => None,
            other => panic!("unexpected replay result: {other:?}"),
        };
        assert_eq!(select(0, Some(State::Pending)), None);
        timeline.advance(at(2));
        assert_eq!(select(90, Some(State::Pending)), None);
        assert_eq!(cursor.position().cursor, Cursor::At(at(1)));
        assert_eq!(select(100, Some(State::Ready(vec![]))), Some((1, true)));
        assert_eq!(cursor.position().cursor, Cursor::At(at(2)));
        assert_eq!(select(110, Some(State::Pending)), None);
        timeline.advance(at(3));
        assert_eq!(select(310, Some(State::Pending)), Some((2, false)));
        assert_eq!(select(320, Some(State::Pending)), None);
        timeline.set(Cursor::At(at(4)));
        assert_eq!(select(330, Some(State::Ready(vec![]))), Some((4, true)));
        assert_eq!(select(340, None), None);
        let revision = cursor.position().revision;
        timeline.advance(at(5));
        assert_eq!(select(550, None), None);
        assert_eq!(cursor.position().cursor, Cursor::At(at(5)));
        assert_eq!(cursor.position().revision, revision);
        timeline.advance(at(6));
        assert_eq!(select(800, None), None);
        assert_eq!(select(810, Some(State::Ready(vec![]))), Some((5, true)));
        assert_eq!(cursor.position().cursor, Cursor::At(at(6)));
    }

    #[test]
    fn paces_between_detector_updates_and_bounds_stalls() {
        let start = Instant::now();
        let time = |ms| Time::from_nanos(ms * 1_000_000);
        let mut playback = LiveClock::default();
        let mut step = |ms, latest, watermark: Option<i64>| {
            playback.advance(
                start + Duration::from_millis(ms),
                time(latest),
                watermark.map(time),
            )
        };
        assert_eq!(step(0, 100, Some(50)), time(50));
        assert_eq!(step(10, 100, Some(80)), time(60));
        assert_eq!(step(40, 100, Some(80)), time(80));
        assert_eq!(step(50, 100, Some(60)), time(80));
        assert_eq!(step(300, 350, Some(80)), time(150));
        assert_eq!(step(310, 360, Some(80)), time(160));
        assert_eq!(step(320, 370, Some(350)), time(170));
        assert_eq!(step(325, 370, None), time(370));
        assert_eq!(step(330, 380, Some(400)), time(375));
        assert_eq!(step(529, 380, Some(350)), time(375));
        assert_eq!(step(530, 380, Some(350)), time(380));
    }
}
