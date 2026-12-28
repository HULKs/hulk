use color_eyre::Result;
use eframe::epaint::{Color32, Stroke};

use coordinate_systems::Ground;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, topic},
};
use types::obstacles::Obstacle;

use crate::panels::map::layer::{Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct Obstacles {
    obstacles: Latest<Vec<Obstacle>>,
}

impl Layer for Obstacles {
    type Space = Ground;
    type Dimensions = ();
    const NAME: &'static str = "Obstacles";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {
            obstacles: query.include(topic::<Vec<Obstacle>>("obstacles").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Ground>,
        _field_dimensions: &(),
    ) -> Result<()> {
        if let Some(SampleRecord {
            value: obstacles, ..
        }) = frame.get(self.obstacles)?.as_deref()
        {
            let hip_height_stroke = Stroke {
                width: 0.025,
                color: Color32::RED,
            };
            let foot_height_stroke = Stroke {
                width: 0.025,
                color: Color32::BLUE,
            };
            for obstacle in obstacles {
                painter.circle_stroke(
                    obstacle.position,
                    obstacle.radius_at_hip_height,
                    hip_height_stroke,
                );
                painter.circle_stroke(
                    obstacle.position,
                    obstacle.radius_at_foot_height,
                    foot_height_stroke,
                );
            }
        }
        Ok(())
    }
}
