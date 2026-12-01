use std::sync::Arc;

use bevy::{camera_controller::pan_orbit_camera::prelude::PanOrbitCamera, prelude::*};
use color_eyre::Result;
use eframe::egui::Ui;
use egui_bevy::BevyWidget;
use egui_material_icons::icons::ICON_MAP;
use ros_z::qos::{QosDurability, QosProfile};
use ros_z_debug::{
    ObservationPolicy, SampleRecord, TargetIdentity,
    query::{
        Cursor, TimeProjection,
        plan::{self, Frame, InputSpec, Selection, Source},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use types::field_dimensions::FieldDimensions;

use super::map_observation::{MapObservation, input, source};
use crate::{
    panel::{Panel, PanelCreationContext, PanelUiContext},
    repaint::ObservationContext,
};

mod field;

#[derive(Clone, PartialEq, Eq, Resource, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    field: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { field: true }
    }
}

#[derive(Default, Resource)]
struct ViewerData {
    field_dimensions: Option<Arc<SampleRecord<FieldDimensions>>>,
}

struct Observations {
    live: bool,
    frame: MapObservation,
}

impl Observations {
    fn live(context: &impl ObservationContext) -> bool {
        context
            .backend()
            .query_connection()
            .cursor
            .position()
            .cursor
            == Cursor::Live
    }

    fn new(context: &impl ObservationContext, _settings: &Settings) -> Result<Self> {
        let target = TargetIdentity::new(context.backend().namespace())?;
        let mut dimensions =
            source::<FieldDimensions>(&target, "field_dimensions", TimeProjection::SourceTime)?;
        let latched = ObservationPolicy::default().with_subscriber_qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        });
        dimensions.live_policy = latched;
        let primary = Source::from(dimensions.clone()).latest(plan::cursor());
        let live = Self::live(context);
        let inputs = vec![InputSpec {
            source: dimensions.into(),
            selection: Selection::latest(),
        }];
        Ok(Self {
            live,
            frame: MapObservation::new(context, primary.attach(inputs))?,
        })
    }
}

impl ViewerData {
    fn from_frame(frame: &Frame, _settings: &Settings) -> Result<Self> {
        Ok(Self {
            field_dimensions: input::<FieldDimensions>(frame, 0).unwrap_or_default().pop(),
        })
    }
}

pub struct Map3DPanel {
    settings: Settings,
    widget: Option<BevyWidget>,
    observations: Option<Observations>,
}

impl Panel for Map3DPanel {
    const STORAGE_ID: &'static str = "map_3d";
    const DISPLAY_NAME: &'static str = "3D Map";
    const ICON: &'static str = ICON_MAP.codepoint;

    fn new(context: PanelCreationContext<'_>) -> Self {
        let settings: Settings = context
            .value
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();
        let widget = context.render_state().map(|render_state| {
            let mut widget = BevyWidget::new(render_state);
            widget
                .bevy_app
                .insert_resource(ViewerData::default())
                .insert_resource(settings.clone())
                .insert_resource(GlobalAmbientLight {
                    color: Color::WHITE,
                    brightness: 600.0,
                    ..default()
                })
                .add_systems(Startup, (field::setup,))
                .add_systems(
                    Update,
                    (
                        position_camera_once,
                        field::visibility,
                        field::update_field_plane,
                    ),
                );
            widget.bevy_app.finish();
            widget.bevy_app.cleanup();
            widget
        });
        Self {
            settings,
            widget,
            observations: None,
        }
    }

    fn save(&self) -> Value {
        serde_json::to_value(&self.settings).expect("settings serialize")
    }

    fn header_ui(&mut self, ui: &mut Ui, _context: PanelUiContext<'_>) {
        ui.menu_button("Layers", |ui| {
            ui.checkbox(&mut self.settings.field, "Field");
        });
    }

    fn ui(&mut self, ui: &mut Ui, context: PanelUiContext<'_>) {
        let Some(widget) = &mut self.widget else {
            ui.label(format!(
                "3D rendering requires WGPU with at least {} storage buffers per shader stage.",
                crate::BEVY_STORAGE_BUFFERS
            ));
            return;
        };
        let binding_changed = self
            .observations
            .as_ref()
            .is_some_and(|observations| !observations.frame.is_bound(&context));
        if binding_changed {
            widget
                .bevy_app
                .world_mut()
                .insert_resource(ViewerData::default());
        }
        if self.observations.as_ref().is_none_or(|observations| {
            binding_changed || observations.live != Observations::live(&context)
        }) {
            self.observations = match Observations::new(&context, &self.settings) {
                Ok(observations) => Some(observations),
                Err(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                    None
                }
            };
        }
        if let Some(observations) = &mut self.observations {
            let mut data = widget.bevy_app.world_mut().resource_mut::<ViewerData>();
            match observations.frame.update(
                data.bypass_change_detection(),
                observations.live,
                |frame| ViewerData::from_frame(frame, &self.settings),
            ) {
                Ok(true) => data.set_changed(),
                Ok(false) => {}
                Err(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                }
            }
        }
        widget
            .bevy_app
            .world_mut()
            .resource_mut::<Settings>()
            .set_if_neq(self.settings.clone());
        ui.add(widget);
    }
}

fn position_camera_once(
    mut positioned: Local<bool>,
    mut cameras: Query<(&mut Transform, &mut PanOrbitCamera), With<Camera3d>>,
) {
    if *positioned {
        return;
    }
    for (mut transform, mut camera) in &mut cameras {
        *transform = Transform::from_xyz(4.0, 6.0, 7.0).looking_at(Vec3::ZERO, Vec3::Y);
        camera.last_anchor_depth = -(transform.translation.length() as f64);
        *positioned = true;
    }
}
