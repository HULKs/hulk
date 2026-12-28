use color_eyre::Result;
use eframe::epaint::{Color32, Stroke};

use coordinate_systems::Ground;
use linear_algebra::Pose2;

use crate::panels::map::layer::Layer;
use ros_z_debug::query::{Frame, FrameQuery};
use twix_visualization::twix_painter::TwixPainter;

pub struct RobotPose {}

impl Layer for RobotPose {
    type Space = Ground;
    type Dimensions = ();
    const NAME: &'static str = "Robot Pose";

    fn new(_query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {})
    }

    fn paint(
        &self,
        _frame: &Frame,
        painter: &TwixPainter<Ground>,
        _field_dimensions: &(),
    ) -> Result<()> {
        let pose_color = Color32::from_white_alpha(127);
        let pose_stroke = Stroke {
            width: 0.02,
            color: Color32::BLACK,
        };
        painter.pose(Pose2::zero(), 0.15, 0.25, pose_color, pose_stroke);
        Ok(())
    }
}
