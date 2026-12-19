use std::sync::Arc;

use eframe::{
    egui::{Context, Id, Ui},
    egui_wgpu::RenderState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::RobotBackend;

pub(crate) fn render_state_id() -> Id {
    Id::unique("render_state")
}

#[derive(Clone)]
pub struct PanelCreationContext<'a> {
    pub backend: Arc<RobotBackend>,
    pub value: Option<&'a Value>,
    pub egui_context: Context,
}

impl PanelCreationContext<'_> {
    pub fn render_state(&self) -> Option<RenderState> {
        self.egui_context
            .data(|data| data.get_temp(render_state_id()))
    }
}

pub struct PanelUiContext<'a> {
    pub backend: &'a Arc<RobotBackend>,
    pub egui_context: &'a Context,
}

pub trait Panel {
    const STORAGE_ID: &'static str;
    const DISPLAY_NAME: &'static str;
    const ICON: &'static str;

    fn new(context: PanelCreationContext<'_>) -> Self;

    fn header_ui(&mut self, _ui: &mut Ui, _context: PanelUiContext<'_>) {}

    /// Focus this panel's topic input on its next render, if it has one.
    fn focus_topic(&mut self) {}

    /// Toggle playback when the pane itself has keyboard focus.
    fn toggle_pause(&mut self) {}

    fn ui(&mut self, ui: &mut Ui, context: PanelUiContext<'_>);

    fn save(&self) -> Value {
        json!({})
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPanel {
    pub kind: String,
    #[serde(default)]
    pub state: Value,
}
