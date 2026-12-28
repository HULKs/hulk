use super::overlays::{
    HorizonOverlay, ObjectDetectionOverlay, PoseDetectionOverlay, ProjectedFieldLinesOverlay,
};
use color_eyre::{Report, Result};
use coordinate_systems::Pixel;
use eframe::egui::{
    PopupCloseBehavior, Ui,
    containers::menu::{MenuButton, MenuConfig},
};
use ros_z_debug::query::{Frame, FrameQuery};
use serde_json::{Value, json};
use twix_visualization::twix_painter::TwixPainter;

pub(super) trait ImageOverlay: Default {
    type Data;
    type Inputs;
    fn bind(query: &mut FrameQuery) -> Result<Self::Inputs>;
    fn decode(inputs: &Self::Inputs, frame: &Frame) -> Result<Option<Self::Data>>;
    fn paint(&self, painter: &TwixPainter<Pixel>, data: &Self::Data);
    fn dropdown_ui(&mut self, _ui: &mut Ui) {}
    fn warning(_data: &Self::Data) -> Option<&Report> {
        None
    }
}

struct Entry<O: ImageOverlay> {
    id: &'static str,
    name: &'static str,
    enabled: bool,
    settings: O,
    inputs: Option<O::Inputs>,
    data: Result<Option<O::Data>>,
}

trait Layer {
    fn bind(&mut self, query: Option<&mut FrameQuery>);
    fn update(&mut self, frame: Option<&Frame>);
    fn paint(&self, painter: &TwixPainter<Pixel>);
    fn ui(&mut self, ui: &mut Ui) -> bool;
    fn save(&self) -> (String, Value);
}

impl<O: ImageOverlay> Layer for Entry<O> {
    fn bind(&mut self, query: Option<&mut FrameQuery>) {
        self.inputs = None;
        if let Some(query) = query.filter(|_| self.enabled) {
            match O::bind(query) {
                Ok(inputs) => self.inputs = Some(inputs),
                Err(error) => self.data = Err(error),
            }
        } else {
            self.data = Ok(None);
        }
    }

    fn update(&mut self, frame: Option<&Frame>) {
        if let Some(inputs) = &self.inputs {
            self.data = match frame {
                Some(frame) => O::decode(inputs, frame),
                None => Ok(None),
            };
        }
    }

    fn paint(&self, painter: &TwixPainter<Pixel>) {
        if let Ok(Some(data)) = &self.data {
            self.settings.paint(painter, data);
        }
    }

    fn ui(&mut self, ui: &mut Ui) -> bool {
        let changed = ui.checkbox(&mut self.enabled, self.name).changed();
        if changed {
            self.settings = O::default();
            self.data = Ok(None);
        }
        if self.enabled {
            ui.indent(self.id, |ui| self.settings.dropdown_ui(ui));
            let error = match &self.data {
                Err(error) => Some(error),
                Ok(Some(data)) => O::warning(data),
                Ok(None) => None,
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
        inputs: None,
        data: Ok(None),
    })
}

pub(super) struct ImageOverlays(Vec<Box<dyn Layer>>);

impl ImageOverlays {
    pub(super) fn new(saved: Option<&Value>) -> Self {
        Self(vec![
            entry::<ProjectedFieldLinesOverlay>(
                "projected_field_lines",
                "Projected Field Lines",
                saved,
            ),
            entry::<HorizonOverlay>("horizon", "Horizon", saved),
            entry::<ObjectDetectionOverlay>("object_detection", "Object Detection", saved),
            entry::<PoseDetectionOverlay>("pose_detection", "Pose Detection", saved),
        ])
    }

    pub(super) fn bind(&mut self, mut query: Option<&mut FrameQuery>) {
        for layer in &mut self.0 {
            layer.bind(query.as_deref_mut());
        }
    }

    pub(super) fn update(&mut self, frame: Option<&Frame>) {
        for layer in &mut self.0 {
            layer.update(frame);
        }
    }

    pub(super) fn paint(&self, painter: &TwixPainter<Pixel>) {
        for layer in &self.0 {
            layer.paint(painter);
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
