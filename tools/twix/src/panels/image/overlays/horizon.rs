use std::time::Duration;

use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::{Color32, Pos2, Stroke};
use linear_algebra::point;
use projection::Horizon;
use ros_z::time::Time;
use ros_z_debug::query::{TimeProjection, plan::Selection};
use twix_visualization::twix_painter::TwixPainter;

use super::{
    super::{
        image_overlay::ImageOverlay,
        inputs::{OverlayInput, OverlayInputs},
    },
    camera::{GroundTransform, camera_inputs, endpoints, ground_at, robot_camera_at},
};

const MAX_GAP: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(in crate::panels::image) struct HorizonOverlay {
    horizon: Option<Horizon>,
}

impl ImageOverlay for HorizonOverlay {
    fn inputs(&self) -> Vec<OverlayInput> {
        let [calibration, kinematics] = camera_inputs(MAX_GAP);
        vec![
            calibration,
            kinematics,
            OverlayInput::new::<GroundTransform>(
                "ground_to_robot",
                Selection::Bracket { max_gap: MAX_GAP },
                TimeProjection::SourceTime,
            ),
        ]
    }

    fn prepare(&mut self, time: Time, inputs: &mut OverlayInputs) -> Result<(), Report> {
        self.horizon = None;
        let Some(camera) = robot_camera_at(inputs, time, MAX_GAP)? else {
            return Ok(());
        };
        self.horizon = inputs
            .decode::<GroundTransform>(2, time)?
            .as_ref()
            .and_then(endpoints)
            .and_then(|samples| ground_at(samples, time, MAX_GAP))
            .and_then(|ground| (camera * ground).horizon());
        Ok(())
    }

    fn image_overlay(&self, painter: &TwixPainter<Pixel>) {
        let Some(horizon) = self.horizon else {
            return;
        };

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
