mod gpu;

pub(crate) use gpu::register_field_renderer;

use std::sync::Arc;

use color_eyre::Report;
use coordinate_systems::{Camera, Field, Pixel};
use eframe::egui::{Color32, Pos2, Stroke};
use linear_algebra::{Isometry3, Point2, Point3};
use projection::Pinhole;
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
    camera::{camera_inputs, robot_camera_at},
    field_markings,
    localized_image::{CAMERA_GAP, POSE_WINDOW, associations_input, localization_at},
    map_observation::localization_inputs,
};
use twix_visualization::twix_painter::TwixPainter;

const NEAR_Z: f32 = 1.0e-4;
const RESIDUAL_STROKE: Stroke = Stroke {
    width: 2.0,
    color: Color32::from_rgb(255, 80, 200),
};

#[derive(Default)]
pub(in crate::panels::image) struct ProjectedFieldLinesOverlay {
    renderer: gpu::FieldRenderer,
}

impl ImageOverlay for ProjectedFieldLinesOverlay {
    type Data = FieldSample;

    fn inputs() -> Result<Vec<OverlayInput>, Report> {
        let [dimensions, status, estimate] = localization_inputs(POSE_WINDOW)?;
        let [calibration, kinematics] = camera_inputs(CAMERA_GAP);
        Ok(vec![
            untracked(calibration),
            tracked(kinematics),
            tracked(estimate),
            untracked(status),
            untracked(dimensions),
            untracked(associations_input()?),
        ])
    }

    fn decode(time: Time, inputs: &[State<Vec<Sample>>]) -> Result<Option<FieldSample>, Report> {
        let [
            calibration,
            kinematics,
            estimates,
            status,
            dimensions,
            associations,
        ] = inputs
        else {
            color_eyre::eyre::bail!("expected six projected field inputs");
        };
        let Some(status) = single::<LocalizationStatus>(status)? else {
            return Ok(None);
        };
        let status = &status.value;
        let Some(projection) = FieldProjection::at(
            samples(calibration)?,
            samples(kinematics)?,
            samples(estimates)?,
            status,
            time,
        )?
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
        let dimensions = sample
            .dimensions
            .as_ref()
            .unwrap_or(&FieldDimensions::SPL_2025);
        let target = painter.egui_painter();
        let rect = target.clip_rect();
        if rect.is_positive() {
            let uniforms = sample.projection.uniforms(painter, dimensions);
            target.add(self.renderer.callback(rect, uniforms));
        }
        if let Some(frame) = &sample.associations {
            sample
                .projection
                .draw_residuals(painter, &frame.value.inner);
        }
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
    intrinsics: Pinhole,
}

impl FieldProjection {
    fn at(
        calibration: &[Sample],
        kinematics: &[Sample],
        estimates: &[Sample],
        status: &LocalizationStatus,
        time: Time,
    ) -> Result<Option<Self>, Report> {
        let Some(camera) = robot_camera_at(calibration, kinematics, time, CAMERA_GAP)? else {
            return Ok(None);
        };
        let Some(robot_to_field) = localization_at(estimates, time, status)? else {
            return Ok(None);
        };
        let field_to_camera = camera.extrinsic * robot_to_field.inverse();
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
            intrinsics: camera.intrinsic,
        }))
    }

    fn draw_residuals(&self, painter: &TwixPainter<Pixel>, frame: &VisualLocalizationFrame) {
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

    fn project(&self, point: Point3<Field>) -> Option<Point2<Pixel>> {
        self.project_camera(self.field_to_camera * point)
    }

    fn project_camera(&self, point: Point3<Camera>) -> Option<Point2<Pixel>> {
        if !point.inner.iter().all(|v| v.is_finite()) || point.z() < NEAR_Z {
            return None;
        }
        self.intrinsics.project(point.coords()).ok()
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

    fn uniforms(&self, painter: &TwixPainter<Pixel>, d: &FieldDimensions) -> gpu::Uniforms {
        let origin = painter.transform_pixel_to_world(Pos2::ZERO);
        let mut data = gpu::Uniforms {
            origin: [origin.x(), origin.y()],
            scale: painter.scaling().recip(),
            half_size: [d.length / 2.0, d.width / 2.0],
            center_radius: d.center_circle_diameter / 2.0,
            corner_radius: d.corner_arc_radius,
            ..Default::default()
        };

        // Field points have z = 0. A singular view leaves inverse depth zero, hiding arcs.
        let projection = self.intrinsics.as_matrix() * self.field_to_camera.inner.to_homogeneous();
        if let Some(inverse) = projection.remove_column(2).try_inverse() {
            for (slot, column) in data.pixel_to_field.iter_mut().zip(inverse.column_iter()) {
                slot[..3].copy_from_slice(column.as_slice());
            }
        }

        let segments = field_markings::segments(d).filter_map(|[a, b]| self.segment(a, b));
        for (index, [a, b]) in segments.enumerate() {
            data.segments[index] = [a.x(), a.y(), b.x(), b.y()];
            data.segment_count += 1;
        }
        data
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;
    use crate::panels::camera::HeadCamera;
    use crate::panels::image::image_overlay::ImageOverlays;
    use crate::panels::tests::{sample, tracking_estimate, tracking_status};
    use kinematics::robot_kinematics::RobotKinematics;
    use linear_algebra::{point, vector};
    use ros_z_debug::{TargetIdentity, query::plan::Frame};
    use serde_json::json;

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
            .any(|shape| matches!(shape.shape, Shape::Callback(_)))
    }

    #[test]
    fn field_lines_render_without_associations() -> Result<(), Report> {
        let time = Time::from_nanos(20);
        let camera = sample(
            "/robot/head_to_left_camera_pixel",
            1,
            20,
            &HeadCamera::new(
                Isometry3::from_translation(vector![0.0, 0.0, 10.0]),
                Pinhole::new(nalgebra::vector![100.0, 100.0], point![100.0, 100.0]),
            ),
        );
        let estimate = sample(
            "/robot/localization/estimate",
            1,
            20,
            &tracking_estimate(20, 0.0),
        );
        let status = sample("/robot/localization/status", 1, 20, &tracking_status(20));
        let mut frame = Frame {
            primary: sample("/robot/inputs/left_image", 1, 20, &7u64),
            inputs: vec![
                State::Pending,
                State::Ready(vec![sample(
                    "/robot/robot_kinematics",
                    1,
                    20,
                    &RobotKinematics::default(),
                )]),
                State::Ready(vec![estimate]),
                State::Ready(vec![status]),
                State::Ready(vec![]),
                State::Ready(vec![]),
            ],
        };
        let mut overlays =
            ImageOverlays::new(Some(&json!({"projected_field_lines":{"active":true}})));
        assert_eq!(
            overlays.inputs(Some(&TargetIdentity::new("/robot")?)).len(),
            6
        );
        let mut renders = |frame: &Frame| {
            overlays.update(Some(frame));
            renders_field_lines(|painter| overlays.paint(painter, time))
        };
        assert!(!renders(&frame));
        frame.inputs[0] = State::Ready(vec![camera]);
        assert!(renders(&frame));
        frame.inputs[5] = State::Failed("associations failed".into());
        let data = ProjectedFieldLinesOverlay::decode(time, &frame.inputs)?.unwrap();
        assert!(ProjectedFieldLinesOverlay::warning(&data).is_some());
        assert!(renders(&frame));
        frame.inputs[0] = State::Failed("camera failed".into());
        assert!(ProjectedFieldLinesOverlay::decode(time, &frame.inputs).is_err());
        assert!(!renders(&frame));
        Ok(())
    }

    #[test]
    fn projection_rejects_invalid_depth_and_clips_crossing_segments() {
        let projection = FieldProjection {
            field_to_camera: Isometry3::from_axis_angle(vector![0.0, -FRAC_PI_2, 0.0]),
            intrinsics: Pinhole::default(),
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
