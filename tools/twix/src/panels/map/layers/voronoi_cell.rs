use behavior_node::node::Blackboard;
use color_eyre::Result;
use coordinate_systems::Field;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, topic},
};

use crate::panels::map::layer::{Latest, Layer};
use twix_visualization::twix_painter::TwixPainter;

pub struct VoronoiCell {
    blackboard: Latest<Blackboard>,
}

impl Layer for VoronoiCell {
    type Space = Field;
    type Dimensions = types::field_dimensions::FieldDimensions;
    const NAME: &'static str = "Voronoi Cells";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {
            blackboard: query.include(topic::<Blackboard>("behavior/blackboard").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Field>,
        _field_dimensions: &types::field_dimensions::FieldDimensions,
    ) -> Result<()> {
        let latest_blackboard_sample = frame.get(self.blackboard)?;

        let Some(SampleRecord {
            value: blackboard, ..
        }) = latest_blackboard_sample.as_deref()
        else {
            return Ok(());
        };

        let Some(grid) = blackboard.voronoi_map.as_ref() else {
            return Ok(());
        };

        painter.voronoi_grid(grid, &blackboard.voronoi_inputs);

        Ok(())
    }
}
