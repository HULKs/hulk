use std::{f32::consts::TAU, sync::Arc};

use color_eyre::Report;
use coordinate_systems::{Camera, Field, Pixel};
use eframe::egui::{Color32, Stroke};
use linear_algebra::{Isometry3, Point2, Point3, point};
use projection::intrinsic::Intrinsic;
use ros_z::time::Time;
use ros_z_debug::{
    SampleRecord,
    query::{
        TimeProjection,
        plan::{Sample, Selection, State},
    },
};
use types::{
    camera_geometry::CameraGeometry,
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, LocalizationStatus},
    time_wrapper::TimeWrapper,
    visual_localization::VisualLocalizationFrame,
};

use super::super::{
    image_overlay::ImageOverlay,
    inputs::{Display, Input, topic, wrapped},
};
use crate::panel::PanelUiContext;
use crate::panels::{
    field_markings,
    localized_image::{CAMERA_GAP, POSE_WINDOW, camera_at, localization_at},
    map_observation::latched_policy,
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
pub(in crate::panels::image) struct ProjectedFieldLinesOverlay {
    inputs: Option<FieldInputs>,
    display: Display<FieldSample>,
}

struct FieldInputs {
    camera: Input,
    estimates: Input,
    status: Input,
    dimensions: Input,
    associations: Input,
}

impl ImageOverlay for ProjectedFieldLinesOverlay {
    fn bind(&mut self, context: Option<&PanelUiContext<'_>>) -> Result<(), Report> {
        *self = Self::default();
        let Some(context) = context else {
            return Ok(());
        };
        let mut dimensions =
            topic::<FieldDimensions>(context, "field_dimensions", TimeProjection::SourceTime)?;
        let mut status = topic::<LocalizationStatus>(context, "localization/status", wrapped()?)?;
        let latched = latched_policy();
        dimensions.live_policy = latched;
        status.live_policy = latched;
        self.inputs = Some(FieldInputs {
            camera: Input::tracked::<TimeWrapper<CameraGeometry>>(
                context,
                "camera_geometry",
                wrapped()?,
                Selection::Bracket {
                    max_gap: CAMERA_GAP,
                },
            )?,
            estimates: Input::tracked::<LocalizationEstimate>(
                context,
                "localization/estimate",
                wrapped()?,
                POSE_WINDOW,
            )?,
            status: Input::new(context, status, Selection::latest())?,
            dimensions: Input::new(context, dimensions, Selection::latest())?,
            associations: Input::new(
                context,
                topic::<TimeWrapper<VisualLocalizationFrame>>(
                    context,
                    "field_mark_association/visual_localization",
                    wrapped()?,
                )?,
                Selection::Exact,
            )?,
        });
        Ok(())
    }

    fn watermark(&self) -> Option<Time> {
        let inputs = self.inputs.as_ref()?;
        [inputs.camera.watermark(), inputs.estimates.watermark()]
            .into_iter()
            .flatten()
            .min()
    }

    fn ready(&mut self, time: Time) -> bool {
        let Some(inputs) = &mut self.inputs else {
            return true;
        };
        self.display.ready(
            time,
            [
                inputs.camera.request(time),
                inputs.estimates.request(time),
                inputs.status.request(time),
                inputs.dimensions.request(time),
                inputs.associations.request(time),
            ],
        )
    }

    fn paint(&mut self, painter: &TwixPainter<Pixel>, time: Time) -> Result<(), Report> {
        let Some(inputs) = &self.inputs else {
            return Ok(());
        };
        let Some(sample) = self.display.get(time, || inputs.decode(time))? else {
            return Ok(());
        };
        sample.projection.draw(
            painter,
            sample.dimensions.as_ref(),
            sample.associations.as_ref().map(|frame| &frame.value.inner),
        );
        if let Some(error) = &sample.error {
            color_eyre::eyre::bail!("{error}");
        }
        Ok(())
    }
}

struct FieldSample {
    projection: FieldProjection,
    dimensions: Option<FieldDimensions>,
    associations: Option<Arc<SampleRecord<TimeWrapper<VisualLocalizationFrame>>>>,
    error: Option<String>,
}

impl FieldInputs {
    fn decode(&self, time: Time) -> Result<Option<FieldSample>, Report> {
        let Some(status) = self.status.single::<LocalizationStatus>()? else {
            return Ok(None);
        };
        let status = &status.value;
        let Some(projection) = FieldProjection::at(
            self.camera.samples()?.to_vec(),
            self.estimates.samples()?,
            status,
            time,
        )?
        else {
            return Ok(None);
        };
        let dimensions = self.dimensions.single::<FieldDimensions>();
        let associations = self
            .associations
            .single::<TimeWrapper<VisualLocalizationFrame>>();
        let error = dimensions
            .as_ref()
            .err()
            .or_else(|| associations.as_ref().err())
            .map(|error| format!("{error:#}"));
        Ok(Some(FieldSample {
            projection,
            dimensions: dimensions.ok().flatten().map(|record| record.value),
            associations: associations.ok().flatten().filter(|record| {
                let frame = &record.value.inner;
                frame.epoch == status.epoch && frame.generation == status.generation
            }),
            error,
        }))
    }
}

struct FieldProjection {
    field_to_camera: Isometry3<Field, Camera>,
    intrinsics: Intrinsic,
}

impl FieldProjection {
    fn at(
        camera: Vec<Sample>,
        estimates: &[Sample],
        status: &LocalizationStatus,
        time: Time,
    ) -> Result<Option<Self>, Report> {
        let Some(camera) = camera_at(Some(&State::Ready(camera)), time)? else {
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

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;
    use crate::panels::tests::{sample, tracking_estimate, tracking_status};
    use color_eyre::eyre::eyre;
    use linear_algebra::vector;

    fn renders_field_lines(paint: impl Fn(&TwixPainter<Pixel>)) -> bool {
        use eframe::egui::{Context, Shape};
        use twix_visualization::twix_painter::Orientation;

        let output = Context::default().run_ui(Default::default(), |ui| {
            let (_, painter) = TwixPainter::allocate(
                ui,
                vector![200.0, 200.0],
                point![0.0, 0.0],
                Orientation::LeftHanded,
            );
            paint(&painter);
        });
        output
            .shapes
            .iter()
            .any(|shape| matches!(shape.shape, Shape::LineSegment { stroke, .. } if stroke.color == FIELD_STROKE.color))
    }

    #[test]
    fn field_lines_render_without_associations() -> Result<(), Report> {
        let time = Time::from_nanos(20);
        let camera = sample(
            "/robot/camera_geometry",
            1,
            20,
            &TimeWrapper {
                time,
                inner: CameraGeometry {
                    robot_to_camera: Isometry3::from_translation(vector![0.0, 0.0, 10.0]),
                    intrinsics: Intrinsic::new(
                        nalgebra::vector![100.0, 100.0],
                        point![100.0, 100.0],
                    ),
                },
            },
        );
        let estimate = sample(
            "/robot/localization/estimate",
            1,
            20,
            &tracking_estimate(20, 0.0),
        );
        let status = tracking_status(20);
        let projection = FieldProjection::at(vec![camera], &[estimate], &status, time)?
            .ok_or_else(|| eyre!("missing projection"))?;
        assert!(renders_field_lines(
            |painter| projection.draw(painter, None, None)
        ));
        Ok(())
    }

    #[test]
    fn projection_rejects_invalid_depth_and_clips_crossing_segments() {
        let projection = FieldProjection {
            field_to_camera: Isometry3::from_axis_angle(vector![0.0, -FRAC_PI_2, 0.0]),
            intrinsics: Intrinsic::default(),
        };
        assert!(projection.project(point![f32::NAN, 0.0, 0.0]).is_none());
        assert!(
            projection
                .segment(point![-2.0, 1.0], point![-1.0, 1.0])
                .is_none()
        );
        let segment = projection
            .segment(point![-1.0, 1.0], point![1.0, 1.0])
            .unwrap();
        assert!(
            segment
                .iter()
                .all(|p| p.inner.iter().all(|v| v.is_finite()))
        );
        assert_eq!(
            projection
                .segment(point![1.0, 1.0], point![-1.0, 1.0])
                .unwrap(),
            [segment[1], segment[0]]
        );
    }
}
