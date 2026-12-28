mod gpu;

pub(crate) use gpu::register_field_renderer;

use std::sync::Arc;

use color_eyre::Report;
use coordinate_systems::{Camera, Field, Pixel};
use eframe::egui::{Color32, Pos2, Stroke};
use linear_algebra::{Isometry3, Point2, Point3};
use projection::Pinhole;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, Input, topic},
};
use types::{
    field_dimensions::FieldDimensions, time_wrapper::TimeWrapper,
    visual_localization::VisualLocalizationFrame,
};

use super::super::image_overlay::ImageOverlay;
use crate::panels::{
    camera::CameraInputs,
    field_markings,
    localized_image::{LocalizationInputs, associations},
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

type Associations = Arc<SampleRecord<TimeWrapper<VisualLocalizationFrame>>>;

pub(in crate::panels::image) struct FieldInputs {
    camera: CameraInputs,
    localization: LocalizationInputs,
    dimensions: Input<Option<Arc<SampleRecord<FieldDimensions>>>>,
    associations: Input<Option<Associations>>,
}

impl ImageOverlay for ProjectedFieldLinesOverlay {
    type Data = FieldSample;
    type Inputs = FieldInputs;

    fn bind(query: &mut FrameQuery) -> Result<FieldInputs, Report> {
        Ok(FieldInputs {
            camera: CameraInputs::new(query),
            localization: LocalizationInputs::new(query)?,
            dimensions: query.include(
                topic::<FieldDimensions>("field_dimensions")
                    .latched()
                    .latest(),
            ),
            associations: query.include(associations()?.exact()),
        })
    }

    fn decode(inputs: &FieldInputs, frame: &Frame) -> Result<Option<FieldSample>, Report> {
        let Some(camera) = inputs.camera.get(frame)? else {
            return Ok(None);
        };
        let Some((robot_to_field, status)) = inputs.localization.get_with_status(frame)? else {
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
        // Keep the projection drawable even when optional data fails to decode.
        let (dimensions, dimensions_error) = optional(frame.get(inputs.dimensions));
        let (associations, associations_error) = optional(frame.get(inputs.associations));
        Ok(Some(FieldSample {
            projection: FieldProjection {
                field_to_camera,
                intrinsics: camera.intrinsic,
            },
            dimensions: dimensions.map(|record| record.value),
            associations: associations.filter(|record| {
                let marks = &record.value.inner;
                marks.epoch == status.value.epoch && marks.generation == status.value.generation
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

fn optional<T>(result: ros_z_debug::Result<Option<T>>) -> (Option<T>, Option<Report>) {
    match result {
        Ok(value) => (value, None),
        Err(error) => (None, Some(error.into())),
    }
}

pub(in crate::panels::image) struct FieldSample {
    projection: FieldProjection,
    dimensions: Option<FieldDimensions>,
    associations: Option<Associations>,
    warning: Option<Report>,
}

struct FieldProjection {
    field_to_camera: Isometry3<Field, Camera>,
    intrinsics: Pinhole,
}

impl FieldProjection {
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
    use linear_algebra::{point, vector};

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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn field_lines_render_without_associations() -> Result<(), Report> {
        use crate::panels::{
            camera::HeadCamera,
            image::{
                DEFAULT_IMAGE_TOPIC,
                tests::{TIMEOUT, black_image, image_context},
            },
            tests::{tracking_estimate, tracking_status},
        };
        use kinematics::robot_kinematics::RobotKinematics;
        use ros_z::qos::{QosDurability, QosProfile};
        use ros_z_debug::query::frame;
        use types::nv12_image::Nv12Image;

        let (context, images) = image_context(None).await;
        let node = context.backend.node();
        let ns = context.backend.namespace();
        let latched = QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        };
        let poses = node
            .publisher(&format!("{ns}/robot_kinematics"))
            .build()
            .await?;
        let calibration = node
            .publisher(&format!("{ns}/head_to_left_camera_pixel"))
            .qos(latched)
            .build()
            .await?;
        let statuses = node
            .publisher(&format!("{ns}/localization/status"))
            .qos(latched)
            .build()
            .await?;
        let estimates = node
            .publisher(&format!("{ns}/localization/estimate"))
            .build()
            .await?;
        let source = topic::<Nv12Image>(DEFAULT_IMAGE_TOPIC).source();
        let mut query = frame(source.clone());
        let mut inputs = ProjectedFieldLinesOverlay::bind(&mut query)?;
        let mut observation = query.observe(&context.backend.query_connection(), &ns)?;
        assert!(images.wait_for_subscribers(1, TIMEOUT).await);
        assert!(poses.wait_for_subscribers(1, TIMEOUT).await);
        assert!(calibration.wait_for_subscribers(1, TIMEOUT).await);
        assert!(statuses.wait_for_subscribers(1, TIMEOUT).await);
        assert!(estimates.wait_for_subscribers(1, TIMEOUT).await);
        let time = node.clock().now();
        images.publish(time, &black_image(1)).await?;
        poses.publish(time, &RobotKinematics::default()).await?;
        statuses
            .publish(time, &tracking_status(time.as_nanos()))
            .await?;
        estimates
            .publish(time, &tracking_estimate(time.as_nanos(), 0.0))
            .await?;
        let camera = HeadCamera::new(
            Isometry3::from_translation(vector![0.0, 0.0, 10.0]),
            Pinhole::new(nalgebra::vector![100.0, 100.0], point![100.0, 100.0]),
        );
        calibration.publish(time, &camera).await?;
        let (selected, data) = tokio::time::timeout(TIMEOUT, async {
            loop {
                if let Some(selected) = observation.snapshot()?
                    && let Some(data) = ProjectedFieldLinesOverlay::decode(&inputs, &selected)?
                {
                    return Ok::<_, Report>((selected, data));
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;
        let overlay = ProjectedFieldLinesOverlay::default();
        let renders =
            |data: &FieldSample| renders_field_lines(|painter| overlay.paint(painter, data));
        assert!(renders(&data));
        // A handle from another query forces a read error even without a publisher.
        let mut other = frame(source);
        inputs.associations = other.include(associations()?.exact());
        let data = ProjectedFieldLinesOverlay::decode(&inputs, &selected)?.unwrap();
        assert!(ProjectedFieldLinesOverlay::warning(&data).is_some());
        assert!(renders(&data));
        inputs.camera = CameraInputs::new(&mut other);
        assert!(ProjectedFieldLinesOverlay::decode(&inputs, &selected).is_err());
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
