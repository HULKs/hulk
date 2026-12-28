use std::sync::Arc;

use color_eyre::Result;
use convert_case::{Case, Casing};
use eframe::egui::Ui;
use log::error;
use serde_json::{Value, json};

use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, Input},
};

use twix_visualization::twix_painter::TwixPainter;

pub type Latest<T> = Input<Option<Arc<SampleRecord<T>>>>;
pub type History<T> = Input<Vec<Arc<SampleRecord<T>>>>;

pub trait Layer: Sized {
    type Space;
    type Dimensions;
    const NAME: &'static str;
    fn new(query: &mut FrameQuery) -> Result<Self>;
    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Self::Space>,
        field_dimensions: &Self::Dimensions,
    ) -> Result<()>;
}

pub struct EnabledLayer<T> {
    active: bool,
    layer: Option<T>,
    error: Option<String>,
}

impl<T: Layer> EnabledLayer<T> {
    pub fn new(value: Option<&Value>, active: bool) -> Self {
        let active = value
            .and_then(|value| value.get(T::NAME.to_case(Case::Snake)))
            .and_then(|value| value.get("active"))
            .and_then(|value| value.as_bool())
            .unwrap_or(active);
        Self {
            active,
            layer: None,
            error: None,
        }
    }

    pub fn declare(&mut self, query: &mut FrameQuery) -> Result<bool> {
        self.layer = self.active.then(|| T::new(query)).transpose()?;
        Ok(self.active)
    }

    pub fn checkbox(&mut self, ui: &mut Ui) -> bool {
        let changed = ui.checkbox(&mut self.active, T::NAME).changed();
        if changed {
            self.error = None;
        }
        changed
    }

    pub fn paint(
        &mut self,
        frame: &Frame,
        target: Option<(&TwixPainter<T::Space>, &T::Dimensions)>,
    ) {
        if let (Some(layer), Some((painter, field_dimensions))) = (&self.layer, target) {
            let error = layer
                .paint(frame, painter, field_dimensions)
                .err()
                .map(|error| format!("{error:#}"));
            if self.error != error {
                if let Some(error) = &error {
                    error!(
                        "map panel: failed to paint map overlay {}: {}",
                        T::NAME,
                        error
                    );
                }
                self.error = error;
            }
        }
    }

    pub fn save(&self) -> Value {
        json!({
            "active": self.active,
        })
    }
}
