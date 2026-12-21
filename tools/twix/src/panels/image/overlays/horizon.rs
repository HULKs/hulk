use std::time::Duration;

use crate::panel::PanelUiContext;
use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::{Color32, Pos2, Stroke};
use linear_algebra::point;
use projection::{camera_matrix::CameraMatrix, horizon::Horizon};
use ros_z::time::Time;
use ros_z_debug::query::{TemporalMatch, decode_record, plan::Selection};
use twix_visualization::twix_painter::TwixPainter;
use types::time_wrapper::TimeWrapper;

use super::{
    super::{
        image_overlay::ImageOverlay,
        inputs::{Display, Input, wrapped},
    },
    camera::projected_camera_at,
};

#[derive(Default)]
pub(in crate::panels::image) struct HorizonOverlay {
    camera: Option<Input>,
    display: Display<Horizon>,
}

impl ImageOverlay for HorizonOverlay {
    fn bind(&mut self, context: Option<&PanelUiContext<'_>>) -> Result<(), Report> {
        *self = Self::default();
        if let Some(context) = context {
            self.camera = Some(Input::tracked::<TimeWrapper<CameraMatrix>>(
                context,
                "camera_matrix",
                wrapped()?,
                Selection::Bracket {
                    max_gap: Duration::from_millis(100),
                },
            )?);
        }
        Ok(())
    }

    fn watermark(&self) -> Option<Time> {
        self.camera.as_ref()?.watermark()
    }

    fn ready(&mut self, time: Time) -> bool {
        self.camera
            .as_mut()
            .is_none_or(|camera| self.display.ready(time, [camera.request(time)]))
    }

    fn paint(&mut self, painter: &TwixPainter<Pixel>, time: Time) -> Result<(), Report> {
        let Some(camera) = &self.camera else {
            return Ok(());
        };
        let Some(horizon) = self.display.get(time, || {
            let records = match camera.samples()? {
                [one] => TemporalMatch::Exact(decode_record(&one.record, &one.topic)?),
                [before, after] => TemporalMatch::Bracket {
                    before: decode_record(&before.record, &before.topic)?,
                    after: decode_record(&after.record, &after.topic)?,
                },
                _ => return Ok(None),
            };
            Ok(projected_camera_at(&records, time).and_then(|camera| camera.horizon))
        })?
        else {
            return Ok(());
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
        Ok(())
    }
}
