use std::sync::Arc;

use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::{Align2, Color32, FontId, Stroke, Ui};
use ros_z::time::Time;
use ros_z_debug::{
    SampleRecord,
    query::plan::{Sample, Selection, State},
};
use twix_visualization::twix_painter::TwixPainter;
use types::{
    object_detection::YOLOObjectLabel,
    pose_detection::{Keypoint, Pose},
    time_wrapper::TimeWrapper,
};

use super::super::{
    image_overlay::ImageOverlay,
    inputs::{OverlayInput, single, tracked},
};
use super::{confidence_ui, prediction_colors};
use crate::panels::sample::timed_input;

const POSE_SKELETON_KEYPOINT_LINE_MAPPING: [(usize, usize); 16] = [
    (0, 1),
    (0, 2),
    (1, 3),
    (2, 4),
    (5, 6),
    (5, 11),
    (6, 12),
    (11, 12),
    (5, 7),
    (6, 8),
    (7, 9),
    (8, 10),
    (11, 13),
    (12, 14),
    (13, 15),
    (14, 16),
];

pub(in crate::panels::image) struct PoseDetectionOverlay {
    bounding_box_confidence_threshold: f32,
    keypoint_confidence_threshold: f32,
}

impl Default for PoseDetectionOverlay {
    fn default() -> Self {
        Self {
            bounding_box_confidence_threshold: 0.5,
            keypoint_confidence_threshold: 0.8,
        }
    }
}

type Detections = TimeWrapper<Vec<Pose<YOLOObjectLabel>>>;

impl ImageOverlay for PoseDetectionOverlay {
    type Data = Arc<SampleRecord<Detections>>;

    fn inputs() -> Result<Vec<OverlayInput>, Report> {
        let poses = timed_input::<Detections>("detected_poses", Selection::Exact)?;
        Ok(vec![tracked(poses)])
    }

    fn decode(_time: Time, inputs: &[State<Vec<Sample>>]) -> Result<Option<Self::Data>, Report> {
        single(&inputs[0])
    }

    fn dropdown_ui(&mut self, ui: &mut Ui) {
        confidence_ui(
            ui,
            "Bounding box confidence",
            &mut self.bounding_box_confidence_threshold,
        );
        confidence_ui(
            ui,
            "Keypoint confidence",
            &mut self.keypoint_confidence_threshold,
        );
    }

    fn paint(&self, painter: &TwixPainter<Pixel>, sample: &Self::Data) {
        for pose in &sample.value.inner {
            if pose.object.bounding_box.confidence < self.bounding_box_confidence_threshold {
                continue;
            }
            let keypoints: [Keypoint; 17] = pose.keypoints.into();
            let color = prediction_colors::PERSON_POSE;
            for (start, end) in POSE_SKELETON_KEYPOINT_LINE_MAPPING {
                if keypoints[start].confidence < self.keypoint_confidence_threshold
                    || keypoints[end].confidence < self.keypoint_confidence_threshold
                {
                    continue;
                }
                painter.line_segment(
                    keypoints[start].point,
                    keypoints[end].point,
                    Stroke::new(1.0, color),
                );
            }
            for keypoint in keypoints {
                if keypoint.confidence < self.keypoint_confidence_threshold {
                    continue;
                }
                painter.circle_filled(keypoint.point, 1.0, color);
                painter.floating_text(
                    keypoint.point,
                    Align2::RIGHT_BOTTOM,
                    format!("{:.2}", keypoint.confidence),
                    FontId::default(),
                    Color32::WHITE,
                );
            }
            painter.detection_box(
                pose.object.bounding_box,
                format!("{:.2?}", pose.object.label),
                color,
            );
        }
    }
}
