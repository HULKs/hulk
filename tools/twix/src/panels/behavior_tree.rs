use std::sync::Arc;

use color_eyre::Result;
use eframe::egui::Ui;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, Input, topic},
};
use twix_visualization::behavior_tree::BehaviorTreeVisualizer;
use types::behavior_tree::NodeTrace;

use crate::{
    panel::{Panel, PanelCreationContext, PanelUiContext},
    panels::presentation::Presentation,
    repaint::ObservationContext,
};

type Trace = Option<Arc<SampleRecord<NodeTrace>>>;

struct TreeQuery {
    presentation: Presentation,
    layout: Input<Trace>,
    trace: Input<Trace>,
    layout_id: Option<ros_z::pubsub::PublicationId>,
    displayed: Option<Frame>,
}

impl TreeQuery {
    fn new(context: &impl ObservationContext) -> Result<Self> {
        let mut query = FrameQuery::from_inputs();
        let layout = query.include(
            topic::<NodeTrace>("behavior/tree_layout")
                .latched()
                .latest(),
        );
        let trace = query.include(topic::<NodeTrace>("behavior/trace").latest());
        Ok(Self {
            presentation: Presentation::new(context, query)?,
            layout,
            trace,
            layout_id: None,
            displayed: None,
        })
    }
}

#[derive(Default)]
pub struct BehaviorTreePanel {
    query: Option<TreeQuery>,
    visualizer: BehaviorTreeVisualizer,
}

impl BehaviorTreePanel {
    fn update(&mut self, context: &impl ObservationContext, ui: &mut Ui) -> Result<()> {
        let query = match &mut self.query {
            Some(query) if query.presentation.is_bound(context) => query,
            slot => {
                *slot = None;
                self.visualizer.clear();
                slot.insert(TreeQuery::new(context)?)
            }
        };
        match query.presentation.update(context) {
            Ok(Some(frame)) => query.displayed = Some(frame),
            Ok(None) => {}
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, format!("{error:#}"));
            }
        }
        let Some(frame) = &query.displayed else {
            return Ok(());
        };
        for message in frame.diagnostics() {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        let mut read = |input| {
            frame.get(input).unwrap_or_else(|error| {
                ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                None
            })
        };
        let layout = read(query.layout);
        let trace = read(query.trace);
        let layout_id = layout.as_ref().map(|record| record.publication_id);
        if query.layout_id != layout_id {
            // The visualizer otherwise treats layouts with the same root name as identical.
            self.visualizer.clear();
            query.layout_id = layout_id;
        }
        self.visualizer.show(
            ui,
            layout.as_deref().map(|record| &record.value),
            trace_for_layout(&layout, &trace),
        );
        Ok(())
    }
}

fn trace_for_layout<'a>(layout: &Trace, trace: &'a Trace) -> Option<&'a NodeTrace> {
    let layout = layout.as_ref()?;
    trace
        .as_ref()
        .filter(|trace| trace.effective_time >= layout.effective_time)
        .map(|trace| &trace.value)
}

impl Panel for BehaviorTreePanel {
    const STORAGE_ID: &'static str = "behavior_tree";
    const DISPLAY_NAME: &'static str = "Behavior Tree";
    const ICON: &'static str = egui_material_icons::icons::ICON_FAMILY_HISTORY.codepoint;

    fn new(_context: PanelCreationContext<'_>) -> Self {
        Self::default()
    }

    fn ui(&mut self, ui: &mut Ui, context: PanelUiContext<'_>) {
        if let Err(error) = self.update(&context, ui) {
            ui.colored_label(ui.visuals().error_fg_color, format!("{error:#}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::tests::sample;
    use ros_z_debug::query::decode_record;
    use types::behavior_tree::Status;

    #[test]
    fn replacement_layout_waits_for_a_current_trace() -> Result<()> {
        let record = |topic, time| {
            let node = NodeTrace {
                name: "root".into(),
                status: Status::Success,
                children: vec![],
            };
            let row = sample(topic, time as u64, time, &node);
            decode_record::<NodeTrace>(&row.record, &row.topic).map(Some)
        };
        let trace = record("/behavior/trace", 2)?;
        for (time, expected) in [(1, true), (2, true), (3, false)] {
            let layout = record("/behavior/tree_layout", time)?;
            assert_eq!(trace_for_layout(&layout, &trace).is_some(), expected);
        }
        Ok(())
    }
}
