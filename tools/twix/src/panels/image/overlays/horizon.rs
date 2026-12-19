use std::time::Duration;

use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::{Color32, Pos2, Stroke};
use linear_algebra::point;
use projection::{camera_matrix::CameraMatrix, horizon::Horizon};
use ros_z::time::Time;
use ros_z_debug::query::{
    TemporalMatch, decode_record,
    plan::{Sample, Selection, State},
};
use twix_visualization::twix_painter::TwixPainter;
use types::time_wrapper::TimeWrapper;

use super::{
    super::{
        image_overlay::ImageOverlay,
        inputs::{OverlayInput, samples, tracked},
    },
    camera::projected_camera_at,
};
use crate::panels::sample::timed_input;

#[derive(Default)]
pub(in crate::panels::image) struct HorizonOverlay;

impl ImageOverlay for HorizonOverlay {
    type Data = Horizon;

    fn inputs() -> Result<Vec<OverlayInput>, Report> {
        let camera = timed_input::<TimeWrapper<CameraMatrix>>(
            "camera_matrix",
            Selection::Bracket {
                max_gap: Duration::from_millis(100),
            },
        )?;
        Ok(vec![tracked(camera)])
    }

    fn decode(time: Time, inputs: &[State<Vec<Sample>>]) -> Result<Option<Horizon>, Report> {
        let records = match samples(&inputs[0])? {
            [one] => TemporalMatch::Exact(decode_record(&one.record, &one.topic)?),
            [before, after] => TemporalMatch::Bracket {
                before: decode_record(&before.record, &before.topic)?,
                after: decode_record(&after.record, &after.topic)?,
            },
            _ => return Ok(None),
        };
        Ok(projected_camera_at(&records, time).and_then(|camera| camera.horizon))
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
