use ros_z::time::Time;
use std::time::{Duration, Instant};

pub(super) const MAX_LAG: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(super) struct Playback {
    previous: Option<(Instant, Time)>,
    latest_since: Option<(Time, Instant)>,
}

impl Playback {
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
    use super::*;

    #[test]
    fn paces_between_detector_updates_and_bounds_stalls() {
        let start = Instant::now();
        let time = |ms| Time::from_nanos(ms * 1_000_000);
        let mut playback = Playback::default();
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
