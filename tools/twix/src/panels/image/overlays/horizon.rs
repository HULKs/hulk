use std::time::Duration;

use super::super::image_overlay::ImageOverlay;
use crate::panels::camera::{CameraInputs, GroundTransform, endpoints, ground_at};
use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::{Color32, Pos2, Stroke};
use linear_algebra::point;
use projection::Horizon;
use ros_z_debug::query::{Bracket, Frame, FrameQuery, Input, topic};
use twix_visualization::twix_painter::TwixPainter;

const MAX_GAP: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(in crate::panels::image) struct HorizonOverlay;

impl ImageOverlay for HorizonOverlay {
    type Data = Horizon;
    type Inputs = (CameraInputs, Input<Option<Bracket<GroundTransform>>>);

    fn bind(query: &mut FrameQuery) -> Result<Self::Inputs, Report> {
        Ok((
            CameraInputs::with_gap(query, MAX_GAP),
            query.prefer(topic::<GroundTransform>("ground_to_robot").bracket(MAX_GAP)),
        ))
    }

    fn decode((camera, ground): &Self::Inputs, frame: &Frame) -> Result<Option<Horizon>, Report> {
        let (Some(time), Some(camera)) = (frame.time(), camera.get(frame)?) else {
            return Ok(None);
        };
        let Some(poses) = frame.get(*ground)? else {
            return Ok(None);
        };
        Ok(ground_at(endpoints(&poses), time, MAX_GAP)
            .and_then(|ground| (camera * ground).horizon()))
    }

    fn paint(&self, painter: &TwixPainter<Pixel>, horizon: &Horizon) {
        let painter_rect = painter.pixel_rect();
        let left = painter.transform_pixel_to_world(Pos2::new(painter_rect.left(), 0.0));
        let left_horizon_height = horizon.y_at_x(left.x());
        let right = painter.transform_pixel_to_world(Pos2::new(painter_rect.right(), 0.0));
        let right_horizon_height = horizon.y_at_x(right.x());

        painter.line_segment(
            point![left.x(), left_horizon_height],
            point![right.x(), right_horizon_height],
            Stroke::new(3.0, Color32::GREEN),
        );
        painter.circle_stroke(
            horizon.vanishing_point,
            5.0,
            Stroke::new(3.0, Color32::GREEN),
        );
    }
}
