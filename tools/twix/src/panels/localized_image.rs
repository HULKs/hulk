use std::{sync::Arc, time::Duration};

use color_eyre::Result;
use coordinate_systems::{Field, Robot};
use linear_algebra::Isometry3;
use ros_z::time::Time;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, Input, Topic, topic},
};
use types::{
    localization::{LocalizationEstimate, LocalizationState, LocalizationStatus},
    time_wrapper::TimeWrapper,
    visual_localization::VisualLocalizationFrame,
};

pub(super) fn associations() -> Result<Topic<TimeWrapper<VisualLocalizationFrame>>> {
    Ok(topic("field_mark_association/visual_localization").timestamp(".time")?)
}

type Status = Arc<SampleRecord<LocalizationStatus>>;

pub(super) struct LocalizationInputs {
    status: Input<Option<Status>>,
    estimates: Input<Vec<Arc<SampleRecord<LocalizationEstimate>>>>,
}

impl LocalizationInputs {
    pub(super) fn new(query: &mut FrameQuery) -> Result<Self> {
        let radius = Duration::from_millis(100);
        Ok(Self {
            status: query.include(
                topic::<LocalizationStatus>("localization/status")
                    .timestamp(".time")?
                    .latched()
                    .latest(),
            ),
            estimates: query.prefer(
                topic::<LocalizationEstimate>("localization/estimate")
                    .timestamp(".time")?
                    .around(radius, radius),
            ),
        })
    }

    pub(super) fn get_with_status(
        &self,
        frame: &Frame,
    ) -> Result<Option<(Isometry3<Robot, Field>, Status)>> {
        let (Some(anchor), Some(status)) = (frame.time(), frame.get(self.status)?) else {
            return Ok(None);
        };
        if status.value.state != LocalizationState::Tracking {
            return Ok(None);
        }
        let estimates = frame.get(self.estimates)?;
        Ok(
            localization_at(estimates.iter().map(|r| &r.value), anchor, &status.value)
                .map(|pose| (pose, status)),
        )
    }
}

fn localization_at<'a>(
    poses: impl IntoIterator<Item = &'a LocalizationEstimate>,
    anchor: Time,
    status: &LocalizationStatus,
) -> Option<Isometry3<Robot, Field>> {
    let mut before = None;
    for estimate in poses {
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
            return Some(robot_to_field);
        }
        before = Some(robot_to_field);
    }
    before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::tests::{tracking_estimate, tracking_status};

    #[test]
    fn exposure_prefers_a_matching_pose_at_or_after_the_image() {
        let pose = |time| tracking_estimate(time, time as f64);
        let mut wrong_generation = pose(30);
        wrong_generation.generation += 1;
        let mut wrong_epoch = pose(30);
        wrong_epoch.epoch += 1;
        let mut missing = pose(30);
        missing.robot_to_field = None;

        let anchor = Time::from_nanos(20);
        let status = tracking_status(0);
        for (poses, expected) in [
            (vec![pose(10), pose(30)], Some(30.0)),
            (vec![pose(20), pose(30)], Some(20.0)),
            (vec![pose(10), wrong_generation], Some(10.0)),
            (vec![wrong_epoch], None),
            (vec![missing], None),
        ] {
            let selected = localization_at(&poses, anchor, &status);
            assert_eq!(selected.map(|pose| pose.inner.translation.x), expected);
        }
    }
}
