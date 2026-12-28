use std::time::Duration;

use super::super::{
    image_overlay::ImageOverlay,
    inputs::{OverlayInput, samples, tracked, untracked},
};
use crate::panels::{
    camera::{GroundTransform, camera_inputs, endpoints, ground_at, robot_camera_at},
    sample::source,
};
use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::{Color32, Pos2, Stroke};
use linear_algebra::point;
use projection::Horizon;
use ros_z::time::Time;
use ros_z_debug::query::{
    TimeProjection,
    plan::{InputSpec, Sample, Selection, State},
};
use twix_visualization::twix_painter::TwixPainter;
const MAX_GAP: Duration = Duration::from_millis(100);
#[derive(Default)]
pub(in crate::panels::image) struct HorizonOverlay;

impl ImageOverlay for HorizonOverlay {
    type Data = Horizon;

    fn inputs() -> Result<Vec<OverlayInput>, Report> {
        let [calibration, kinematics] = camera_inputs(MAX_GAP);
        Ok(vec![
            untracked(calibration),
            tracked(kinematics),
            tracked(InputSpec {
                source: source::<GroundTransform>("ground_to_robot", TimeProjection::SourceTime)
                    .into(),
                selection: Selection::Bracket { max_gap: MAX_GAP },
            }),
        ])
    }
    fn decode(time: Time, inputs: &[State<Vec<Sample>>]) -> Result<Option<Horizon>, Report> {
        let Some(camera) =
            robot_camera_at(samples(&inputs[0])?, samples(&inputs[1])?, time, MAX_GAP)?
        else {
            return Ok(None);
        };
        let Some(records) = endpoints::<GroundTransform>(samples(&inputs[2])?)? else {
            return Ok(None);
        };
        Ok(ground_at(
            records.each_ref().map(|r| (r.source_time, &r.value)),
            time,
            MAX_GAP,
        )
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
