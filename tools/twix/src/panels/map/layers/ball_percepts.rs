use color_eyre::Result;
use eframe::epaint::{Color32, Stroke};

use coordinate_systems::Ground;
use linear_algebra::Point2;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, topic},
};
use types::ball_percept::BallPercept;

use crate::panels::map::layer::{Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct BallPercepts {
    ball_percepts: Latest<Vec<BallPercept>>,
}

impl Layer for BallPercepts {
    type Space = Ground;
    type Dimensions = ();
    const NAME: &'static str = "Ball Percepts";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {
            ball_percepts: query
                .include(topic::<Vec<BallPercept>>("ball_filter/ball_percepts").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Ground>,
        _field_dimensions: &(),
    ) -> Result<()> {
        let latest_sample = frame.get(self.ball_percepts)?;

        let Some(SampleRecord {
            value: ball_percepts,
            ..
        }) = latest_sample.as_deref()
        else {
            return Ok(());
        };

        for percept in ball_percepts {
            let position = Point2::from(percept.percept_in_ground.mean);
            let covariance = percept.percept_in_ground.covariance;

            let stroke = Stroke::new(0.01_f32, Color32::BLACK);
            painter.covariance(
                position,
                covariance,
                stroke,
                Color32::YELLOW.gamma_multiply(0.5),
            );
            painter.ball(position, 0.07_f32, Color32::WHITE);
        }

        Ok(())
    }
}
