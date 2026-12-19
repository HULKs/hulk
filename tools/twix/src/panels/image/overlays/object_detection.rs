use std::sync::Arc;

use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::Ui;
use ros_z::time::Time;
use ros_z_debug::{
    SampleRecord,
    query::{
        TimeProjection,
        plan::{InputSpec, Sample, Selection, State},
    },
};
use twix_visualization::twix_painter::TwixPainter;
use types::object_detection::{Object, RobocupObjectLabel};

use super::super::{
    image_overlay::ImageOverlay,
    inputs::{OverlayInput, single, tracked},
};
use crate::panels::sample::source;

use super::{confidence_ui, prediction_colors};

pub(in crate::panels::image) struct ObjectDetectionOverlay {
    confidence_threshold: f32,
}

impl Default for ObjectDetectionOverlay {
    fn default() -> Self {
        Self {
            confidence_threshold: 0.5,
        }
    }
}

type Detections = Vec<Object<RobocupObjectLabel>>;

impl ImageOverlay for ObjectDetectionOverlay {
    type Data = Arc<SampleRecord<Detections>>;

    fn inputs() -> Result<Vec<OverlayInput>, Report> {
        Ok(vec![tracked(InputSpec {
            source: source::<Detections>("detected_objects", TimeProjection::SourceTime).into(),
            selection: Selection::Exact,
        })])
    }

    fn decode(_time: Time, inputs: &[State<Vec<Sample>>]) -> Result<Option<Self::Data>, Report> {
        single(&inputs[0])
    }

    fn dropdown_ui(&mut self, ui: &mut Ui) {
        confidence_ui(ui, "Confidence", &mut self.confidence_threshold);
    }

    fn paint(&self, painter: &TwixPainter<Pixel>, sample: &Self::Data) {
        for detection in &sample.value {
            let bounding_box = detection.bounding_box;
            if bounding_box.confidence < self.confidence_threshold {
                continue;
            }
            painter.detection_box(
                bounding_box,
                detection.label.into(),
                prediction_colors::robocup_object(detection.label),
            );
        }
    }
}
