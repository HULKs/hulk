use crate::panel::PanelUiContext;

use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::{DragValue, Ui};
use ros_z::time::Time;
use ros_z_debug::query::TimeProjection;
use twix_visualization::twix_painter::TwixPainter;
use types::object_detection::{Object, RobocupObjectLabel};

use super::super::{image_overlay::ImageOverlay, inputs::Detector};

use super::prediction_colors;

pub(in crate::panels::image) struct ObjectDetectionOverlay {
    confidence_threshold: f32,
    detector: Option<Detector<Detections>>,
}

impl Default for ObjectDetectionOverlay {
    fn default() -> Self {
        Self {
            confidence_threshold: 0.5,
            detector: None,
        }
    }
}

type Detections = Vec<Object<RobocupObjectLabel>>;

impl ImageOverlay for ObjectDetectionOverlay {
    fn bind(&mut self, context: Option<&PanelUiContext<'_>>) -> Result<(), Report> {
        self.detector = None;
        if let Some(context) = context {
            self.detector = Some(Detector::new(
                context,
                "detected_objects",
                TimeProjection::SourceTime,
            )?);
        }
        Ok(())
    }

    fn watermark(&self) -> Option<Time> {
        self.detector.as_ref()?.watermark()
    }

    fn dropdown_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label("Confidence");
            ui.add(
                DragValue::new(&mut self.confidence_threshold)
                    .range(0.0..=1.0)
                    .speed(0.01)
                    .fixed_decimals(2),
            );
        });
    }

    fn reset_settings(&mut self) {
        *self = Self::default();
    }

    fn ready(&mut self, time: Time) -> bool {
        self.detector
            .as_mut()
            .is_none_or(|detector| detector.ready(time))
    }

    fn paint(&mut self, painter: &TwixPainter<Pixel>, time: Time) -> Result<(), Report> {
        let Some(detector) = &mut self.detector else {
            return Ok(());
        };
        let Some(object_detections) = detector.get(time)? else {
            return Ok(());
        };
        paint_bounding_boxes(painter, object_detections, self.confidence_threshold);
        Ok(())
    }
}

fn paint_bounding_boxes(
    painter: &TwixPainter<Pixel>,
    detections: &[Object<RobocupObjectLabel>],
    confidence_threshold: f32,
) {
    for detection in detections {
        let bounding_box = detection.bounding_box;
        if bounding_box.confidence < confidence_threshold {
            continue;
        }
        painter.detection_box(
            bounding_box,
            detection.label.into(),
            prediction_colors::robocup_object(detection.label),
        );
    }
}
