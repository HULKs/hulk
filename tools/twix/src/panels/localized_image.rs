use std::{slice::from_ref, time::Duration};

use ros_z_debug::query::plan::{self, Expr, InputSpec, Sample, Source};

// Image transport on Wi-Fi can itself take more than 200 ms.
pub(super) const LIVE_LOOKBACK: Duration = Duration::from_millis(500);
pub(super) fn live_image(
    images: &Source,
    required: &[InputSpec],
    preferences: &[InputSpec],
    fallback: Expr<Option<Sample>>,
) -> Expr<Option<Sample>> {
    let matching = |brackets: &[InputSpec], detections: &[InputSpec]| {
        let inputs = [brackets, detections].concat();
        let candidate = images.latest_within(plan::cursor(), LIVE_LOOKBACK, &inputs);
        // An unresolved optional source must allow the next fallback to run.
        images.exact(plan::available([candidate.effective_time()]).min())
    };
    let with_detections = |brackets: &[InputSpec], mut fallback| {
        if preferences.len() > 1 {
            for detector in preferences.iter().rev() {
                fallback = matching(brackets, from_ref(detector)).or_else(fallback);
            }
        }
        matching(brackets, preferences).or_else(fallback)
    };
    let mut primary = fallback;
    if !preferences.is_empty() {
        primary = with_detections(&[], primary);
    }
    if !required.is_empty() {
        primary = matching(required, &[]).or_else(primary);
        if !preferences.is_empty() {
            primary = with_detections(required, primary);
        }
    }
    primary
}
