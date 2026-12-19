use super::{
    inputs::OverlayInput,
    overlays::{
        HorizonOverlay, ObjectDetectionOverlay, PoseDetectionOverlay, ProjectedFieldLinesOverlay,
    },
};
use crate::panels::sample::InputIdentity;
use color_eyre::{Report, Result, eyre::eyre};
use coordinate_systems::Pixel;
use eframe::egui::{
    PopupCloseBehavior, Ui,
    containers::menu::{MenuButton, MenuConfig},
};
use ros_z::time::Time;
use ros_z_debug::{
    TargetIdentity,
    query::plan::{Frame, Sample, State},
};
use serde_json::{Value, json};
use std::ops::Range;
use twix_visualization::twix_painter::TwixPainter;

pub(super) trait ImageOverlay: Default {
    type Data;
    fn inputs() -> Result<Vec<OverlayInput>>;
    fn decode(time: Time, inputs: &[State<Vec<Sample>>]) -> Result<Option<Self::Data>>;
    fn paint(&self, painter: &TwixPainter<Pixel>, data: &Self::Data);
    fn dropdown_ui(&mut self, _ui: &mut Ui) {}
    fn warning(_data: &Self::Data) -> Option<&Report> {
        None
    }
}

struct Prepared<T> {
    time: Time,
    inputs: InputIdentity,
    data: Result<Option<T>>,
}

struct Entry<O: ImageOverlay> {
    id: &'static str,
    name: &'static str,
    enabled: bool,
    settings: O,
    slots: Result<Range<usize>>,
    prepared: Option<Prepared<O::Data>>,
}

trait Layer {
    fn bind(&mut self, target: Option<&TargetIdentity>, inputs: &mut Vec<OverlayInput>);
    fn update(&mut self, frame: Option<&Frame>);
    fn paint(&self, painter: &TwixPainter<Pixel>, time: Time);
    fn ui(&mut self, ui: &mut Ui) -> bool;
    fn save(&self) -> (String, Value);
}

impl<O: ImageOverlay> Layer for Entry<O> {
    fn bind(&mut self, target: Option<&TargetIdentity>, inputs: &mut Vec<OverlayInput>) {
        let Some(target) = target.filter(|_| self.enabled) else {
            self.slots = Ok(0..0);
            self.prepared = None;
            return;
        };
        self.slots = O::inputs().and_then(|mut declared| {
            for input in &mut declared {
                input.spec.source.resolve_topics(target)?;
            }
            let start = inputs.len();
            inputs.extend(declared);
            Ok(start..inputs.len())
        });
        if self.slots.is_err() {
            self.prepared = None;
        }
    }

    fn update(&mut self, frame: Option<&Frame>) {
        let (Some(frame), Ok(slots)) = (frame, &self.slots) else {
            self.prepared = None;
            return;
        };
        if !self.enabled || slots.is_empty() {
            return;
        }
        let time = frame.primary.record.time;
        let inputs = frame.inputs.get(slots.clone());
        if let (Some(p), Some(inputs)) = (&self.prepared, inputs)
            && p.time == time
            && p.inputs.matches(inputs)
        {
            return;
        }
        self.prepared = Some(Prepared {
            time,
            inputs: InputIdentity::new(inputs.unwrap_or_default()),
            data: inputs
                .ok_or_else(|| eyre!("missing overlay inputs"))
                .and_then(|inputs| O::decode(time, inputs)),
        });
    }

    fn paint(&self, painter: &TwixPainter<Pixel>, time: Time) {
        if let Some(prepared) = &self.prepared
            && prepared.time == time
            && let Ok(Some(data)) = &prepared.data
        {
            self.settings.paint(painter, data);
        }
    }

    fn ui(&mut self, ui: &mut Ui) -> bool {
        let changed = ui.checkbox(&mut self.enabled, self.name).changed();
        if changed {
            self.settings = O::default();
            self.prepared = None;
        }
        if self.enabled {
            ui.indent(self.id, |ui| self.settings.dropdown_ui(ui));
            let error = match self.prepared.as_ref().map(|p| &p.data) {
                Some(Err(error)) => Some(error),
                Some(Ok(Some(data))) => O::warning(data),
                _ => self.slots.as_ref().err(),
            };
            if let Some(error) = error {
                ui.colored_label(ui.visuals().error_fg_color, format!("{error:#}"));
            }
        }
        changed
    }

    fn save(&self) -> (String, Value) {
        (self.id.into(), json!({"active":self.enabled}))
    }
}

fn entry<O: ImageOverlay + 'static>(
    id: &'static str,
    name: &'static str,
    saved: Option<&Value>,
) -> Box<dyn Layer> {
    Box::new(Entry {
        id,
        name,
        enabled: saved
            .and_then(|v| v[id]["active"].as_bool())
            .unwrap_or_default(),
        settings: O::default(),
        slots: Ok(0..0),
        prepared: None,
    })
}

pub(super) struct ImageOverlays(Vec<Box<dyn Layer>>);

impl ImageOverlays {
    pub(super) fn new(saved: Option<&Value>) -> Self {
        Self(vec![
            entry::<HorizonOverlay>("horizon", "Horizon", saved),
            entry::<ObjectDetectionOverlay>("object_detection", "Object Detection", saved),
            entry::<PoseDetectionOverlay>("pose_detection", "Pose Detection", saved),
            entry::<ProjectedFieldLinesOverlay>(
                "projected_field_lines",
                "Projected Field Lines",
                saved,
            ),
        ])
    }

    pub(super) fn inputs(&mut self, target: Option<&TargetIdentity>) -> Vec<OverlayInput> {
        let mut inputs = Vec::new();
        for layer in &mut self.0 {
            layer.bind(target, &mut inputs);
        }
        inputs
    }

    pub(super) fn update(&mut self, frame: Option<&Frame>) {
        for layer in &mut self.0 {
            layer.update(frame);
        }
    }

    pub(super) fn paint(&self, painter: &TwixPainter<Pixel>, time: Time) {
        for layer in &self.0 {
            layer.paint(painter, time);
        }
    }

    pub(super) fn ui(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        MenuButton::new("Overlays")
            .config(MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside))
            .ui(ui, |ui| {
                for layer in &mut self.0 {
                    changed |= layer.ui(ui);
                }
            });
        changed
    }

    pub(super) fn save(&self) -> Value {
        Value::Object(self.0.iter().map(|layer| layer.save()).collect())
    }
}
