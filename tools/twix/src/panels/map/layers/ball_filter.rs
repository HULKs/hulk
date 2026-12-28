use color_eyre::Result;
use eframe::epaint::{Color32, Stroke};

use ball_filter::{BallFilter as BallFiltering, BallMode};
use coordinate_systems::Ground;
use linear_algebra::{Point, vector};
use ros_z_debug::query::{Frame, FrameQuery, topic};

use crate::panels::map::layer::{Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct BallFilter {
    filter: Latest<BallFiltering>,
}

impl Layer for BallFilter {
    type Space = Ground;
    type Dimensions = ();
    const NAME: &'static str = "Ball Filter";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {
            filter: query.include(topic::<BallFiltering>("ball_filter/ball_filter_state").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Ground>,
        _field_dimensions: &(),
    ) -> Result<()> {
        if let Some(ros_z_debug::SampleRecord { value: filter, .. }) =
            frame.get(self.filter)?.as_deref()
        {
            for hypothesis in &filter.hypotheses {
                let stroke = Stroke::new(0.01_f32, Color32::BLACK);
                match hypothesis.mode {
                    BallMode::Resting(resting) => {
                        let position = Point::from(resting.mean.xy());
                        let covariance = resting.covariance.fixed_view::<2, 2>(0, 0).into_owned();
                        let yellow = Color32::from_rgba_unmultiplied(255, 255, 0, 100);
                        painter.covariance(position, covariance, stroke, yellow);
                        painter.target(position, 0.02, stroke, yellow);
                    }
                    BallMode::Moving(moving) => {
                        let position = Point::from(moving.mean.xy());
                        let covariance = moving.covariance.fixed_view::<2, 2>(0, 0).into_owned();
                        let pink = Color32::from_rgba_unmultiplied(255, 102, 204, 100);
                        painter.covariance(position, covariance, stroke, pink);
                        painter.target(position, 0.02, stroke, pink);

                        let velocity = vector![moving.mean.z, moving.mean.w];
                        let velocity_target = position + velocity;
                        painter.line_segment(position, velocity_target, stroke)
                    }
                }
            }
        }

        Ok(())
    }
}
