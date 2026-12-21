use super::overlays::{
    HorizonOverlay, ObjectDetectionOverlay, PoseDetectionOverlay, ProjectedFieldLinesOverlay,
};
use crate::{panel::PanelUiContext, repaint::ObservationContext};
use color_eyre::Report;
use coordinate_systems::Pixel;
use eframe::egui::{
    PopupCloseBehavior, Ui,
    containers::menu::{MenuButton, MenuConfig},
};
use ros_z::time::Time;
use ros_z_debug::query::Cursor;
use serde_json::{Value, json};
use twix_visualization::twix_painter::TwixPainter;

pub(super) trait ImageOverlay {
    fn dropdown_ui(&mut self, _ui: &mut Ui) {}
    fn reset_settings(&mut self) {}
    fn bind(&mut self, context: Option<&PanelUiContext<'_>>) -> Result<(), Report>;
    fn watermark(&self) -> Option<Time> {
        None
    }
    fn ready(&mut self, _time: Time) -> bool {
        true
    }
    fn paint(&mut self, painter: &TwixPainter<Pixel>, time: Time) -> Result<(), Report>;
}

enum Binding {
    Inactive,
    Active { live: bool },
    Failed(String),
}

struct OverlayEntry {
    id: &'static str,
    name: &'static str,
    enabled: bool,
    overlay: Box<dyn ImageOverlay>,
    binding: Binding,
    error: Option<String>,
}

impl OverlayEntry {
    fn new(id: &'static str, name: &'static str, overlay: impl ImageOverlay + 'static) -> Self {
        Self {
            id,
            name,
            enabled: false,
            overlay: Box::new(overlay),
            binding: Binding::Inactive,
            error: None,
        }
    }
}

pub(super) struct ImageOverlays {
    entries: Vec<OverlayEntry>,
    binding: Option<(String, u64)>,
}

impl ImageOverlays {
    pub(super) fn new(value: Option<&Value>) -> Self {
        let mut entries = vec![
            OverlayEntry::new("horizon", "Horizon", HorizonOverlay::default()),
            OverlayEntry::new(
                "object_detection",
                "Object Detection",
                ObjectDetectionOverlay::default(),
            ),
            OverlayEntry::new(
                "pose_detection",
                "Pose Detection",
                PoseDetectionOverlay::default(),
            ),
            OverlayEntry::new(
                "projected_field_lines",
                "Projected Field Lines",
                ProjectedFieldLinesOverlay::default(),
            ),
        ];
        for entry in &mut entries {
            entry.enabled = value
                .and_then(|v| v.get(entry.id))
                .and_then(|v| v.get("active"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
        }
        Self {
            entries,
            binding: None,
        }
    }

    pub(super) fn sync(&mut self, context: &impl ObservationContext, supported: bool) {
        let backend = context.backend();
        let binding = supported.then(|| (backend.namespace(), backend.presentation_identity().0));
        let changed = self.binding != binding;
        self.binding = binding;
        let live = backend.query_connection().cursor.position().cursor == Cursor::Live;
        for entry in &mut self.entries {
            let active = supported && entry.enabled;
            // Keep live history on pause; detectors first enabled while paused need a watermark on resume.
            let needs_binding = match entry.binding {
                Binding::Inactive => active,
                Binding::Active { live: false } if live => true,
                _ => !active || changed,
            };
            if !needs_binding {
                continue;
            }
            let context = PanelUiContext {
                backend,
                egui_context: &context.egui_context(),
            };
            let _runtime = backend.runtime_handle().enter();
            let result = entry.overlay.bind(active.then_some(&context));
            entry.binding = match result {
                Ok(()) if active => Binding::Active { live },
                Ok(()) => Binding::Inactive,
                Err(error) => Binding::Failed(format!("{error:#}")),
            };
            entry.error = None;
        }
    }

    pub(super) fn watermark(&self) -> Option<Time> {
        self.entries
            .iter()
            .filter(|entry| matches!(entry.binding, Binding::Active { .. }))
            .filter_map(|entry| entry.overlay.watermark())
            .min()
    }

    pub(super) fn ready(&mut self, time: Time) -> bool {
        let mut ready = true;
        for entry in &mut self.entries {
            if matches!(entry.binding, Binding::Active { .. }) {
                // Start every overlay's query even if another is still pending.
                ready &= entry.overlay.ready(time);
            }
        }
        ready
    }

    pub(super) fn paint(&mut self, painter: &TwixPainter<Pixel>, time: Time) {
        for entry in &mut self.entries {
            if matches!(entry.binding, Binding::Active { .. }) {
                entry.error = entry
                    .overlay
                    .paint(painter, time)
                    .err()
                    .map(|error| format!("{error:#}"));
            }
        }
    }

    pub(super) fn ui(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        MenuButton::new("Overlays")
            .config(MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside))
            .ui(ui, |ui| {
                for entry in &mut self.entries {
                    if ui.checkbox(&mut entry.enabled, entry.name).changed() {
                        changed = true;
                        entry.overlay.reset_settings();
                        entry.error = None;
                    }
                    if entry.enabled {
                        ui.indent(entry.id, |ui| entry.overlay.dropdown_ui(ui));
                    }
                    if let Binding::Failed(error) = &entry.binding {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    } else if let Some(error) = &entry.error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                }
            });
        changed
    }

    pub(super) fn save(&self) -> Value {
        Value::Object(
            self.entries
                .iter()
                .map(|entry| (entry.id.into(), json!({"active":entry.enabled})))
                .collect(),
        )
    }
}
