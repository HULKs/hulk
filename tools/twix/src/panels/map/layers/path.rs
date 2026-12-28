use color_eyre::Result;
use eframe::{egui::Stroke, epaint::Color32};

use coordinate_systems::Ground;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, topic},
};
use types::{motion_command::MotionCommand, path::traits::EndPoints};

use crate::panels::map::layer::{Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct Path {
    motion_command: Latest<MotionCommand>,
}

impl Layer for Path {
    type Space = Ground;
    type Dimensions = ();
    const NAME: &'static str = "Path";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {
            motion_command: query
                .include(topic::<MotionCommand>("behavior/motion_command").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Ground>,
        _field_dimensions: &(),
    ) -> Result<()> {
        if let Some(SampleRecord {
            value:
                MotionCommand::Walk {
                    path,
                    target_orientation,
                    ..
                },
            ..
        }) = frame.get(self.motion_command)?.as_deref()
        {
            let path_end_point = path.end_point();
            let target_direction = target_orientation.as_unit_vector();
            painter.line_segment(
                path_end_point,
                path_end_point + target_direction * 0.1,
                Stroke::new(0.01_f32, Color32::PURPLE),
            );
            painter.path(path, Color32::BLUE, Color32::LIGHT_BLUE, 0.025);
        }
        Ok(())
    }
}
