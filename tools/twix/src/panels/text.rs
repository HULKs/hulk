use std::sync::Arc;

use eframe::egui::{ScrollArea, TextEdit, Ui};
use ros_z::dynamic::{DynamicPayload, SelectionError, ValuePath};
use ros_z_debug::SampleRecord;
use serde_json::{Value, json};

use crate::{
    panel::{Panel, PanelCreationContext, PanelUiContext},
    repaint::LatestTopic,
    topic_source::TopicSourceEditor,
};

pub struct TextPanel {
    source: TopicSourceEditor,
    pretty: bool,
    observation: LatestTopic,
    render_cache: RenderedRecordCache,
}

#[derive(Default)]
struct RenderedRecordCache {
    sample: Option<Arc<SampleRecord<DynamicPayload>>>,
    field_path: String,
    selection_error: Option<SelectionError>,
    value: Option<Value>,
    pretty: Option<String>,
    compact: Option<String>,
}

impl Panel for TextPanel {
    const STORAGE_ID: &'static str = "text";
    const DISPLAY_NAME: &'static str = "Text";
    const ICON: &'static str = egui_material_icons::icons::ICON_TEXT_FIELDS.codepoint;

    fn new(context: PanelCreationContext<'_>) -> Self {
        let topic = context
            .value
            .and_then(|value| value.get("topic"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let pretty = context
            .value
            .and_then(|value| value.get("pretty"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let field_path = context
            .value
            .and_then(|value| value.get("field_path"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();

        let mut panel = Self {
            source: TopicSourceEditor::new(topic, field_path),
            pretty,
            observation: Default::default(),
            render_cache: Default::default(),
        };
        panel.observation.bind(&context, panel.source.topic());
        panel
    }

    fn focus_topic(&mut self) {
        self.source.request_focus();
    }

    fn header_ui(&mut self, ui: &mut Ui, context: PanelUiContext<'_>) {
        if self.observation.bind(&context, self.source.topic()) {
            self.render_cache = RenderedRecordCache::default();
        }
        ui.vertical(|ui| {
            ui.spacing_mut().text_edit_width = ui
                .spacing()
                .text_edit_width
                .min((ui.available_width() - 55.0).max(0.0));
            ui.horizontal_wrapped(|ui| {
                self.source.ui(
                    ui,
                    context.backend,
                    self.render_cache
                        .sample
                        .as_ref()
                        .map(|sample| &sample.value),
                );
                ui.checkbox(&mut self.pretty, "Pretty");
            });
        });
    }

    fn ui(&mut self, ui: &mut Ui, context: PanelUiContext<'_>) {
        if self.observation.bind(&context, self.source.topic()) {
            self.render_cache = RenderedRecordCache::default();
        }
        if self.source.topic().is_empty() {
            ui.label("Enter a topic.");
            return;
        }

        ScrollArea::both()
            .id_salt("text-panel-content")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                let sample = match self.observation.latest(ui) {
                    Ok(sample) => sample,
                    Err(error) => {
                        self.render_cache = RenderedRecordCache::default();
                        ui.colored_label(ui.visuals().error_fg_color, error);
                        return;
                    }
                };
                self.render_cache.refresh(sample, self.source.field_path());
                if let Some(error) = &self.render_cache.selection_error {
                    let color = if error.is_unavailable() {
                        ui.visuals().warn_fg_color
                    } else {
                        ui.visuals().error_fg_color
                    };
                    ui.colored_label(color, error.to_string());
                }

                if self.render_cache.sample.is_none() {
                    ui.label("no data yet");
                }
                if let Some(rendered) = self.render_cache.rendered_json_buffer(self.pretty) {
                    ui.add(
                        TextEdit::multiline(rendered)
                            .font(eframe::egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .interactive(false),
                    );
                }
            });
    }

    fn save(&self) -> Value {
        json!({
            "topic": self.source.topic(),
            "field_path": self.source.field_path(),
            "pretty": self.pretty,
        })
    }
}

impl RenderedRecordCache {
    fn refresh(&mut self, sample: Option<Arc<SampleRecord<DynamicPayload>>>, field_path: &str) {
        if same_sample(self.sample.as_ref(), sample.as_ref()) && self.field_path == field_path {
            return;
        }

        self.sample = sample;
        self.field_path = field_path.to_owned();
        self.selection_error = None;
        self.value = None;
        self.pretty = None;
        self.compact = None;

        let Some(record) = &self.sample else {
            return;
        };
        match field_path
            .parse::<ValuePath>()
            .and_then(|path| path.select(&record.value))
        {
            Ok(value) => self.value = Some(value.to_json(Default::default())),
            Err(error) => self.selection_error = Some(error),
        }
    }

    fn rendered_json_buffer(&mut self, pretty: bool) -> Option<&mut String> {
        let value = self.value.as_ref()?;
        let rendered = if pretty {
            &mut self.pretty
        } else {
            &mut self.compact
        };

        if rendered.is_none() {
            *rendered = Some(render_json(value, pretty));
        }

        rendered.as_mut()
    }

    #[cfg(test)]
    fn replace_json_for_test(&mut self, value: Value) {
        self.value = Some(value);
        self.pretty = None;
        self.compact = None;
    }
}

fn same_sample(
    current: Option<&Arc<SampleRecord<DynamicPayload>>>,
    next: Option<&Arc<SampleRecord<DynamicPayload>>>,
) -> bool {
    match (current, next) {
        (Some(current), Some(next)) => Arc::ptr_eq(current, next),
        (None, None) => true,
        _ => false,
    }
}

fn render_json(value: &Value, pretty: bool) -> String {
    let rendered = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    };

    rendered.unwrap_or_else(|error| format!("failed to render JSON: {error}"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use eframe::egui::Context;
    use serde_json::json;

    use crate::{backend::RobotBackend, panel::PanelCreationContext};

    use super::{Panel, RenderedRecordCache, TextPanel};

    #[test]
    fn render_cache_reuses_serialized_json_for_unchanged_sample_and_format() {
        let mut cache = RenderedRecordCache::default();
        cache.replace_json_for_test(json!({ "answer": 42 }));

        let first = cache.rendered_json_buffer(true).unwrap().as_ptr();
        let second = cache.rendered_json_buffer(true).unwrap().as_ptr();

        assert_eq!(first, second);
    }

    #[test]
    fn render_cache_exposes_mutable_display_buffer_for_unchanged_sample_and_format() {
        let mut cache = RenderedRecordCache::default();
        cache.replace_json_for_test(json!({ "answer": 42 }));

        let rendered = cache.rendered_json_buffer(true).unwrap();
        rendered.push_str("\nlocal display state");

        assert!(
            cache
                .rendered_json_buffer(true)
                .unwrap()
                .ends_with("local display state")
        );
    }

    #[test]
    fn save_preserves_topic_field_and_pretty_flag() {
        let panel = TextPanel {
            source: crate::topic_source::TopicSourceEditor::new(
                "/output/text".to_owned(),
                ".pose.x".to_owned(),
            ),
            pretty: false,
            observation: Default::default(),
            render_cache: Default::default(),
        };

        assert_eq!(
            panel.save(),
            json!({
                "topic": "/output/text",
                "field_path": ".pose.x",
                "pretty": false,
            })
        );
        assert_eq!(
            serde_json::to_value(crate::SelectablePanel::TextPanel(Box::new(panel))).unwrap(),
            json!({"kind": "text", "state": {"topic": "/output/text", "field_path": ".pose.x", "pretty": false}})
        );
    }

    #[test]
    fn new_restores_saved_topic_without_current_tokio_runtime() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime should build");
        let backend = Arc::new(
            runtime
                .block_on(RobotBackend::isolated_for_test(
                    runtime.handle().clone(),
                    "/".to_string(),
                ))
                .expect("backend should build"),
        );
        for field_path in [None, Some(".pose.x")] {
            let mut saved = json!({
                "topic": "/output/text",
                "pretty": true,
                "time_projection": {"Field": {"path": ".legacy_stamp", "encoding": "RosZTime"}},
            });
            if let Some(path) = field_path {
                saved["field_path"] = path.into();
            }
            let panel = TextPanel::new(PanelCreationContext {
                backend: Arc::clone(&backend),
                value: Some(&saved),
                egui_context: Context::default(),
            });
            assert_eq!(panel.source.topic(), "/output/text");
            assert_eq!(panel.source.field_path(), field_path.unwrap_or_default());
            assert_eq!(
                panel.save(),
                json!({
                    "topic": "/output/text", "field_path": field_path.unwrap_or_default(), "pretty": true,
                })
            );
        }
    }
}
