use std::time::Duration;

use color_eyre::Result;
use coordinate_systems::{Field, Ground, Robot};
use linear_algebra::{Isometry2, Isometry3};
use ros_z_debug::{
    TargetIdentity,
    query::{
        TimeEncoding, TimeProjection,
        plan::{Frame, InputSpec, Selection},
    },
};
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, LocalizationStatus},
    time_wrapper::TimeWrapper,
};

use super::ground_to_field_at;
use crate::{
    panels::map_observation::{
        DIMENSIONS, ESTIMATE, MapObservation, STATUS, base_inputs, input, source,
    },
    repaint::ObservationContext,
};

#[derive(Default)]
pub(super) struct MapData {
    pub(super) field_dimensions: Option<FieldDimensions>,
    pub(super) ground_to_field: Option<Isometry2<Ground, Field>>,
}

impl MapData {
    pub(super) fn observe(context: &impl ObservationContext) -> Result<MapObservation> {
        let target = TargetIdentity::new(context.backend().namespace())?;
        let payload_time = TimeProjection::field(".time", TimeEncoding::RosZTime)?;
        let (primary, mut inputs) = base_inputs(&target, &payload_time, Selection::latest())?;
        inputs.push(InputSpec {
            source: source::<TimeWrapper<Option<Isometry3<Ground, Robot>>>>(
                &target,
                "ground_to_robot",
                payload_time,
            )?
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
        let ground = input::<TimeWrapper<Option<Isometry3<Ground, Robot>>>>(frame, 3)?;
        let ground_to_field = estimate
            .last()
            .zip(status.last())
            .and_then(|(estimate, status)| {
                let ground = ground
                    .iter()
                    .min_by_key(|record| record.value.time.abs_diff(estimate.value.time))?;
                ground_to_field_at(&estimate.value, &status.value, &ground.value)
            });
        Ok(Self {
            field_dimensions: dimensions.last().map(|record| record.value),
            ground_to_field,
        })
    }
}
