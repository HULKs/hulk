use std::{f32::consts::TAU, sync::Arc};

use color_eyre::Report;
use coordinate_systems::{Camera, Field, Pixel};
use eframe::egui::{Color32, Stroke};
use linear_algebra::{Isometry3, Point2, Point3, point};
use projection::intrinsic::Intrinsic;
use ros_z::time::Time;
use ros_z_debug::{
    SampleRecord,
    query::plan::{Sample, State},
};
use types::{
    field_dimensions::FieldDimensions, localization::LocalizationStatus, time_wrapper::TimeWrapper,
    visual_localization::VisualLocalizationFrame,
};

use super::super::{
    image_overlay::ImageOverlay,
    inputs::{OverlayInput, samples, single, tracked, untracked},
};
use crate::panels::{
    field_markings,
    localized_image::{
        POSE_WINDOW, associations_input, camera_at, geometry_input, localization_at,
    },
    map_observation::localization_inputs,
};
use twix_visualization::twix_painter::TwixPainter;

const NEAR_Z: f32 = 1.0e-4;
const FIELD_STROKE: Stroke = Stroke {
    width: 2.0,
    color: Color32::from_rgb(80, 220, 255),
};
const RESIDUAL_STROKE: Stroke = Stroke {
    width: 2.0,
    color: Color32::from_rgb(255, 80, 200),
};

#[derive(Default)]
pub(in crate::panels::image) struct ProjectedFieldLinesOverlay;

impl ImageOverlay for ProjectedFieldLinesOverlay {
    type Data = FieldSample;

    fn inputs() -> Result<Vec<OverlayInput>, Report> {
        let [dimensions, status, estimate] = localization_inputs(POSE_WINDOW)?;
        Ok(vec![
            tracked(geometry_input()?),
            tracked(estimate),
            untracked(status),
            untracked(dimensions),
            untracked(associations_input()?),
        ])
    }

    fn decode(time: Time, inputs: &[State<Vec<Sample>>]) -> Result<Option<FieldSample>, Report> {
        let [camera, estimates, status, dimensions, associations] = inputs else {
            color_eyre::eyre::bail!("expected five projected field inputs");
        };
        let Some(status) = single::<LocalizationStatus>(status)? else {
            return Ok(None);
        };
        let status = &status.value;
        let Some(projection) =
            FieldProjection::at(samples(camera)?, samples(estimates)?, status, time)?
        else {
            return Ok(None);
        };
        // Keep the projection drawable even when optional data fails to decode.
        let (dimensions, dimensions_error) = optional(single::<FieldDimensions>(dimensions));
        let (associations, associations_error) =
            optional(single::<TimeWrapper<VisualLocalizationFrame>>(associations));
        Ok(Some(FieldSample {
            projection,
            dimensions: dimensions.map(|record| record.value),
            associations: associations.filter(|record| {
                let frame = &record.value.inner;
                frame.epoch == status.epoch && frame.generation == status.generation
            }),
            warning: dimensions_error.or(associations_error),
        }))
    }

    fn warning(sample: &FieldSample) -> Option<&Report> {
        sample.warning.as_ref()
    }

    fn paint(&self, painter: &TwixPainter<Pixel>, sample: &FieldSample) {
        sample.projection.draw(
            painter,
            sample.dimensions.as_ref(),
            sample.associations.as_ref().map(|frame| &frame.value.inner),
        );
    }
}

fn optional<T>(result: Result<Option<T>, Report>) -> (Option<T>, Option<Report>) {
    match result {
        Ok(value) => (value, None),
        Err(error) => (None, Some(error)),
    }
}

pub(in crate::panels::image) struct FieldSample {
    projection: FieldProjection,
    dimensions: Option<FieldDimensions>,
    associations: Option<Arc<SampleRecord<TimeWrapper<VisualLocalizationFrame>>>>,
    warning: Option<Report>,
}

struct FieldProjection {
    field_to_camera: Isometry3<Field, Camera>,
    intrinsics: Intrinsic,
}

impl FieldProjection {
    fn at(
        camera: &[Sample],
        estimates: &[Sample],
        status: &LocalizationStatus,
        time: Time,
    ) -> Result<Option<Self>, Report> {
        let Some(camera) = camera_at(camera, time)? else {
            return Ok(None);
        };
        let Some(robot_to_field) = localization_at(estimates, time, status)? else {
            return Ok(None);
        };
        let field_to_camera = camera.robot_to_camera * robot_to_field.inverse();
        if !field_to_camera
            .inner
            .to_homogeneous()
            .iter()
            .all(|v| v.is_finite())
        {
            return Ok(None);
        }
        Ok(Some(Self {
            field_to_camera,
            intrinsics: camera.intrinsics,
        }))
    }

    fn draw(
        &self,
        painter: &TwixPainter<Pixel>,
        dimensions: Option<&FieldDimensions>,
        associations: Option<&VisualLocalizationFrame>,
    ) {
        self.draw_field(painter, dimensions.unwrap_or(&FieldDimensions::SPL_2025));
        if let Some(frame) = associations {
            for association in &frame.associations {
                if !association.detection.inner.iter().all(|v| v.is_finite()) {
                    continue;
                }
                if let Some(projected) = self.project(association.field_point) {
                    painter.line_segment(association.detection, projected, RESIDUAL_STROKE);
                    painter.circle_filled(projected, 3.5, RESIDUAL_STROKE.color);
                }
            }
        }
    }

    fn project(&self, point: Point3<Field>) -> Option<Point2<Pixel>> {
        self.project_camera(self.field_to_camera * point)
    }

    fn project_camera(&self, point: Point3<Camera>) -> Option<Point2<Pixel>> {
        if !point.inner.iter().all(|v| v.is_finite()) || point.z() < NEAR_Z {
            return None;
        }
        let pixel = self.intrinsics.project(point.coords());
        pixel.inner.iter().all(|v| v.is_finite()).then_some(pixel)
    }

    fn segment(&self, start: Point2<Field>, end: Point2<Field>) -> Option<[Point2<Pixel>; 2]> {
        let mut start = self.field_to_camera * start.extend(0.0);
        let mut end = self.field_to_camera * end.extend(0.0);
        if !start
            .inner
            .iter()
            .chain(end.inner.iter())
            .all(|v| v.is_finite())
            || (start.z() < NEAR_Z && end.z() < NEAR_Z)
        {
            return None;
        }
        if start.z() < NEAR_Z || end.z() < NEAR_Z {
            let t = (NEAR_Z - start.z()) / (end.z() - start.z());
            let mut clipped = start + (end - start) * t;
            // Keep interpolation roundoff from pushing the clipped endpoint behind the plane.
            clipped.inner.z = NEAR_Z;
            if start.z() < NEAR_Z {
                start = clipped;
            } else {
                end = clipped;
            }
        }
        Some([self.project_camera(start)?, self.project_camera(end)?])
    }

    fn draw_field(&self, painter: &TwixPainter<Pixel>, d: &FieldDimensions) {
        for [start, end] in field_markings::segments(d) {
            if let Some([a, b]) = self.segment(start, end) {
                painter.line_segment(a, b, FIELD_STROKE);
            }
        }
        for arc in field_markings::arcs(d) {
            self.arc(painter, arc);
        }
    }

    fn arc(
        &self,
        painter: &TwixPainter<Pixel>,
        (center, radius, start, end): (Point2<Field>, f32, f32, f32),
    ) {
        if !radius.is_finite() || radius <= 0.0 {
            return;
        }
        let count = ((end - start).abs() / TAU * 256.0).ceil().clamp(1.0, 256.0) as usize;
        let at = |angle: f32| {
            self.project(point![
                center.x() + radius * angle.cos(),
                center.y() + radius * angle.sin(),
                0.0
            ])
        };
        let mut previous = at(start);
        for index in 1..=count {
            let next = at(start + (end - start) * index as f32 / count as f32);
            if let (Some(a), Some(b)) = (previous, next) {
                painter.line_segment(a, b, FIELD_STROKE);
            }
            previous = next;
        }
    }
}
