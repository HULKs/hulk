use eframe::egui::{DragValue, Ui};

mod horizon;
mod object_detection;
mod pose_detection;
mod projected_field_lines;

pub(super) use horizon::HorizonOverlay;
pub(super) use object_detection::ObjectDetectionOverlay;
pub(super) use pose_detection::PoseDetectionOverlay;
pub(super) use projected_field_lines::ProjectedFieldLinesOverlay;
pub(crate) use projected_field_lines::register_field_renderer;
mod prediction_colors;

fn confidence_ui(ui: &mut Ui, label: &str, threshold: &mut f32) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(
            DragValue::new(threshold)
                .range(0.0..=1.0)
                .speed(0.01)
                .fixed_decimals(2),
        );
    });
}
