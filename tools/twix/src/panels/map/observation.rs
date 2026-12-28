use std::time::Duration;

use color_eyre::Result;
use coordinate_systems::{Field, Ground, Robot};
use linear_algebra::{Isometry2, Isometry3};
use ros_z_debug::query::{
    TimeProjection, decode_record,
    plan::{Frame, InputSpec, Selection},
};
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, LocalizationStatus},
};

use super::ground_to_field_at;
use crate::{
    panels::map_observation::{
        DIMENSIONS, ESTIMATE, MapObservation, STATUS, base_inputs, input, samples,
    },
    panels::sample::source,
    repaint::ObservationContext,
};

#[derive(Default)]
pub(super) struct MapData {
    pub(super) field_dimensions: Option<FieldDimensions>,
    pub(super) ground_to_field: Option<Isometry2<Ground, Field>>,
}

impl MapData {
    pub(super) fn observe(context: &impl ObservationContext) -> Result<MapObservation> {
        let (primary, mut inputs) = base_inputs(Selection::latest())?;
        inputs.push(InputSpec {
            source: source::<Option<Isometry3<Ground, Robot>>>(
                "ground_to_robot",
                TimeProjection::SourceTime,
            )
            .into(),
            selection: Selection::Bracket {
                max_gap: Duration::from_millis(200),
            },
        });
        MapObservation::new(context, primary.attach(inputs))
    }

    pub(super) fn from_frame(frame: &Frame) -> Result<Self> {
        let dimensions = input::<FieldDimensions>(frame, DIMENSIONS)?;
        let status = input::<LocalizationStatus>(frame, STATUS)?;
        let estimate = input::<LocalizationEstimate>(frame, ESTIMATE)?;
        let mut nearest = None;
        for sample in samples(frame, 3)? {
            let ground =
                decode_record::<Option<Isometry3<Ground, Robot>>>(&sample.record, &sample.topic)?;
            let Some(estimate) = &estimate else {
                continue;
            };
            let distance = ground.source_time.abs_diff(estimate.value.time);
            if nearest.as_ref().is_none_or(|(best, _)| distance < *best) {
                nearest = Some((distance, ground));
            }
        }
        let ground_to_field = match (estimate, status, nearest) {
            (Some(estimate), Some(status), Some((_, ground))) => ground_to_field_at(
                &estimate.value,
                &status.value,
                ground.source_time,
                ground.value,
            ),
            _ => None,
        };
        Ok(Self {
            field_dimensions: dimensions.map(|record| record.value),
            ground_to_field,
        })
    }
}
