use std::{slice::from_ref, time::Duration};
pub(super) const LIVE_LOOKBACK: Duration = Duration::from_millis(500);

use color_eyre::Result;
use coordinate_systems::{Field, Robot};
use linear_algebra::Isometry3;
use ros_z::time::Time;
use ros_z_debug::query::{
    decode_record,
    plan::{self, Expr, InputSpec, Sample, Selection, Source, State},
};
use types::{
    camera_geometry::{CameraGeometry, interpolate_camera_geometry},
    localization::{LocalizationEstimate, LocalizationState, LocalizationStatus},
    time_wrapper::TimeWrapper,
};

pub(super) const CAMERA_GAP: Duration = Duration::from_millis(200);
pub(super) const POSE_WINDOW: Selection = Selection::Window {
    before: Duration::from_millis(100),
    after: Duration::from_millis(100),
};

pub(super) fn camera_at(
    state: Option<&State<Vec<Sample>>>,
    time: Time,
) -> Result<Option<CameraGeometry>> {
    let Some(State::Ready(samples)) = state else {
        return Ok(None);
    };
    let Some(first) = samples.first() else {
        return Ok(None);
    };
    let geometry = |sample: &Sample| {
        decode_record::<TimeWrapper<CameraGeometry>>(&sample.record, &sample.topic)
    };
    let before = geometry(first)?;
    let after = samples.get(1).map(geometry).transpose()?;
    Ok(interpolate_camera_geometry(
        &before.value,
        &after.as_ref().unwrap_or(&before).value,
        time,
        CAMERA_GAP,
    ))
}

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

pub(super) fn localization_at(
    poses: &[Sample],
    anchor: Time,
    status: &LocalizationStatus,
) -> Result<Option<Isometry3<Robot, Field>>> {
    if status.state != LocalizationState::Tracking {
        return Ok(None);
    }
    let mut before = None;
    for sample in poses {
        let estimate = decode_record::<LocalizationEstimate>(&sample.record, &sample.topic)?;
        let estimate = &estimate.value;
        if estimate.state != LocalizationState::Tracking
            || estimate.epoch != status.epoch
            || estimate.generation != status.generation
        {
            continue;
        }
        let Some(pose) = estimate.robot_to_field else {
            continue;
        };
        let robot_to_field = Isometry3::wrap(pose.pose.inner.cast::<f32>());
        // The window is ordered. Prefer the earliest valid estimate at or after exposure.
        if estimate.time >= anchor {
            return Ok(Some(robot_to_field));
        }
        before = Some(robot_to_field);
    }
    Ok(before)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::tests::{sample, tracking_estimate, tracking_status};

    #[test]
    fn exposure_prefers_a_matching_pose_at_or_after_the_image() -> Result<()> {
        let pose = |time| tracking_estimate(time, time as f64);
        let mut wrong_generation = pose(30);
        wrong_generation.generation += 1;
        let mut wrong_epoch = pose(30);
        wrong_epoch.epoch += 1;
        let mut missing = pose(30);
        missing.robot_to_field = None;

        let anchor = Time::from_nanos(20);
        let status = tracking_status(0);
        let record = |estimate: LocalizationEstimate| {
            let time = estimate.time.as_nanos();
            sample("/localization/estimate", time as u64, time, &estimate)
        };
        let tracked = |time| record(pose(time));
        for (poses, expected) in [
            (vec![tracked(10), tracked(30)], Some(30.0)),
            (vec![tracked(20), tracked(30)], Some(20.0)),
            (vec![tracked(10), record(wrong_generation)], Some(10.0)),
            (vec![record(wrong_epoch)], None),
            (vec![record(missing)], None),
        ] {
            let selected = localization_at(&poses, anchor, &status)?;
            assert_eq!(selected.map(|pose| pose.inner.translation.x), expected);
        }
        Ok(())
    }
}
