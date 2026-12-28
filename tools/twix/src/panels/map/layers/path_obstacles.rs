use behavior_node::node::Blackboard;
use color_eyre::Result;
use eframe::epaint::{Color32, Stroke};

use coordinate_systems::Ground;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, topic},
};
use types::path_obstacles::PathObstacleShape;

use crate::panels::map::layer::{Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct PathObstacles {
    blackboard: Latest<Blackboard>,
}

impl Layer for PathObstacles {
    type Space = Ground;
    type Dimensions = ();
    const NAME: &'static str = "Path Obstacles";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {
            blackboard: query.include(topic::<Blackboard>("behavior/blackboard").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Ground>,
        _field_dimensions: &(),
    ) -> Result<()> {
        let latest_blackboard_sample = frame.get(self.blackboard)?;

        let Some(SampleRecord {
            value: blackboard, ..
        }) = latest_blackboard_sample.as_deref()
        else {
            return Ok(());
        };

        let path_obstacle_stroke = Stroke {
            width: 0.025,
            color: Color32::RED,
        };
        for path_obstacle in &blackboard.path_obstacles_output {
            match path_obstacle.shape {
                PathObstacleShape::Circle(circle) => {
                    painter.circle_stroke(circle.center, circle.radius, path_obstacle_stroke)
                }
                PathObstacleShape::LineSegment(line_segment) => {
                    painter.line_segment(line_segment.0, line_segment.1, path_obstacle_stroke)
                }
            }
        }

        Ok(())
    }
}
