use color_eyre::Result;
use types::field_dimensions::FieldDimensions;

use crate::panels::map::layer::Layer;
use ros_z_debug::query::{Frame, FrameQuery};
use twix_visualization::twix_painter::TwixPainter;

pub struct Field {}

impl Layer for Field {
    type Space = coordinate_systems::Field;
    type Dimensions = FieldDimensions;
    const NAME: &'static str = "Field";

    fn new(_query: &mut FrameQuery) -> Result<Self> {
        Ok(Self {})
    }

    fn paint(
        &self,
        _frame: &Frame,
        painter: &TwixPainter<coordinate_systems::Field>,
        field_dimensions: &FieldDimensions,
    ) -> Result<()> {
        painter.field(field_dimensions);
        Ok(())
    }
}
