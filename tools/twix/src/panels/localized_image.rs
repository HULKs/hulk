use std::{slice::from_ref, time::Duration};

use color_eyre::Result;
use coordinate_systems::{Field, Robot};
use linear_algebra::Isometry3;
use ros_z::time::Time;
use ros_z_debug::query::{
    decode_record,
    plan::{self, Expr, InputSpec, Sample, Source, State},
};
use types::{
    camera_geometry::{CameraGeometry, interpolate_camera_geometry},
    localization::LocalizationEstimate,
    time_wrapper::TimeWrapper,
};

// Image transport on Wi-Fi can itself take more than 200 ms.
pub(super) const LIVE_LOOKBACK: Duration = Duration::from_millis(500);
#[allow(dead_code)]
pub(super) const CAMERA_GAP: Duration = Duration::from_millis(200);

#[allow(dead_code)]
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

#[allow(dead_code)]
pub(super) fn localization_at<'a>(
    estimates: impl Iterator<Item = &'a LocalizationEstimate> + Clone,
    anchor: Time,
    frame_id: Option<(u64, u64)>,
) -> Option<Isometry3<Field, Robot>> {
    let estimates =
        estimates.filter(|estimate| frame_id == Some((estimate.epoch, estimate.generation)));
    let before = estimates
        .clone()
        .filter(|estimate| estimate.time <= anchor)
        .max_by_key(|estimate| estimate.time)?;
    let after = estimates
        .filter(|estimate| estimate.time >= anchor)
        .min_by_key(|estimate| estimate.time)?;
    let gap = after.time.duration_since(before.time);
    if gap > Duration::from_secs(2) {
        return None;
    }
    let fraction = if gap.is_zero() {
        0.0
    } else {
        anchor.duration_since(before.time).as_secs_f64() / gap.as_secs_f64()
    };
    let pose = before
        .robot_to_field?
        .pose
        .inner
        .lerp_slerp(&after.robot_to_field?.pose.inner, fraction);
    Some(Isometry3::wrap(pose.cast::<f32>().inverse()))
}
