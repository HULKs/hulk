use color_eyre::Result;
use coordinate_systems::{Field, Ground, Robot};
use linear_algebra::{Isometry2, Isometry3};
use ros_z_debug::query::{Frame, FrameQuery, frame, topic};
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, LocalizationStatus, MAX_GROUND_POSE_TIME_DISTANCE},
};

use super::{ground_to_field_at, layer::Latest};

pub(super) struct MapInputs {
    dimensions: Latest<FieldDimensions>,
    estimate: Latest<LocalizationEstimate>,
    status: Latest<LocalizationStatus>,
    ground: Latest<Option<Isometry3<Ground, Robot>>>,
}

pub(super) struct MapData {
    pub(super) frame: Frame,
    pub(super) diagnostics: Vec<String>,
    pub(super) field_dimensions: Option<FieldDimensions>,
    pub(super) ground_to_field: Option<Isometry2<Ground, Field>>,
}

impl MapInputs {
    pub(super) fn query() -> Result<(FrameQuery, Self)> {
        let estimate = topic::<LocalizationEstimate>("localization/estimate").timestamp(".time")?;
        let status = topic::<LocalizationStatus>("localization/status")
            .timestamp(".time")?
            .latched();
        let ground = topic::<Option<Isometry3<Ground, Robot>>>("ground_to_robot");
        let dimensions = topic::<FieldDimensions>("field_dimensions").latched();
        let mut query = frame(estimate.source())
            .fallback(ground.source())
            .fallback_to_inputs();
        let inputs = Self {
            dimensions: query.include(dimensions.latest()),
            estimate: query.include(estimate.exact()),
            status: query.include(status.latest()),
            ground: query.prefer(ground.nearest(MAX_GROUND_POSE_TIME_DISTANCE)),
        };
        Ok((query, inputs))
    }

    pub(super) fn read(&self, frame: Frame) -> MapData {
        let mut diagnostics = frame.diagnostics().to_vec();
        let dimensions = optional(
            frame.get(self.dimensions),
            "field_dimensions",
            &mut diagnostics,
        );
        let estimate = optional(
            frame.get(self.estimate),
            "localization/estimate",
            &mut diagnostics,
        );
        let status = optional(
            frame.get(self.status),
            "localization/status",
            &mut diagnostics,
        );
        let ground = optional(frame.get(self.ground), "ground_to_robot", &mut diagnostics);
        let ground_to_field = match (estimate, status, ground) {
            (Some(estimate), Some(status), Some(ground)) => ground_to_field_at(
                &estimate.value,
                &status.value,
                ground.source_time,
                ground.value,
            ),
            _ => None,
        };
        MapData {
            frame,
            diagnostics,
            field_dimensions: dimensions.map(|record| record.value),
            ground_to_field,
        }
    }
}

fn optional<T>(
    result: ros_z_debug::Result<Option<T>>,
    topic: &str,
    diagnostics: &mut Vec<String>,
) -> Option<T> {
    result.unwrap_or_else(|error| {
        if !matches!(&error, ros_z_debug::Error::Query(message) if diagnostics.contains(message)) {
            diagnostics.push(format!("{topic}: {error}"));
        }
        None
    })
}
