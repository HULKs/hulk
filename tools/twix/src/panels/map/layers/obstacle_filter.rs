use color_eyre::Result;
use eframe::epaint::{Color32, Stroke};

use coordinate_systems::Ground;
use linear_algebra::Point2;
use ros_z_debug::query::{Frame, FrameQuery, topic};
use types::obstacle_filter::Hypothesis;

use crate::panels::map::layer::{Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct ObstacleFilter {
    hypotheses: Latest<Vec<Hypothesis>>,
}

impl Layer for ObstacleFilter {
    type Space = Ground;
    type Dimensions = ();
    const NAME: &'static str = "Obstacle Filter";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {
            hypotheses: query
                .include(topic::<Vec<Hypothesis>>("obstacle_filter_hypotheses").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Ground>,
        _field_dimensions: &(),
    ) -> Result<()> {
        if let Some(ros_z_debug::SampleRecord {
            value: hypotheses, ..
        }) = frame.get(self.hypotheses)?.as_deref()
        {
            for hypothesis in hypotheses.iter() {
                let position = Point2::from(hypothesis.state.mean);
                let covariance = hypothesis.state.covariance;
                let stroke = Stroke::new(0.01_f32, Color32::BLACK);
                let fill_color = Color32::from_rgba_unmultiplied(255, 255, 0, 20);
                painter.covariance(position, covariance, stroke, fill_color);
            }
        }

        Ok(())
    }
}
