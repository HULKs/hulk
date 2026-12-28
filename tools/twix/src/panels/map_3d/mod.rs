use std::{sync::Arc, time::Duration};

use bevy::{camera_controller::pan_orbit_camera::prelude::PanOrbitCamera, prelude::*};
use color_eyre::Result;
use coordinate_systems::{Field, Robot};
use eframe::egui::{Ui, UiBuilder};
use egui_bevy::BevyWidget;
use egui_material_icons::icons::ICON_MAP;
use kinematics::robot_kinematics::RobotKinematics;
use linear_algebra::Isometry3;
use ros_z_debug::{
    SampleRecord, TargetIdentity, TopicReference,
    query::{FrameQuery, Input, frame, plan::Sample, topic},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use types::{
    field_dimensions::FieldDimensions, localization::LocalizationEstimate,
    time_wrapper::TimeWrapper, visual_localization::VisualLocalizationFrame,
    world_state::BallState,
};

use super::{
    camera::{CameraInputs, RobotCamera},
    image::{DEFAULT_IMAGE_TOPIC, image_source, is_nv12},
    localized_image::{LocalizationInputs, associations},
    presentation::Presentation,
};
use crate::{
    panel::{Panel, PanelCreationContext, PanelUiContext},
    repaint::ObservationContext,
};
use transforms::*;

mod associations;
mod ball;
mod camera;
mod field;
#[cfg(test)]
mod gpu_test;
#[cfg(test)]
mod producer_test;
mod robot;
mod transforms;

#[derive(Clone, PartialEq, Eq, Resource, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    field: bool,
    robot: bool,
    camera: bool,
    associations: bool,
    ball: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            field: true,
            robot: true,
            camera: true,
            associations: false,
            ball: true,
        }
    }
}

impl Settings {
    fn needs_pose(&self) -> bool {
        self.robot || self.camera || self.associations
    }

    fn has_dynamic_layers(&self) -> bool {
        self.needs_pose() || self.ball
    }
}

#[derive(Default, Resource)]
struct ViewerData {
    field_dimensions: Option<Arc<SampleRecord<FieldDimensions>>>,
    localization: Option<Isometry3<Robot, Field>>,
    robot_kinematics: Option<Arc<SampleRecord<RobotKinematics>>>,
    camera_geometry: Option<RobotCamera>,
    camera_frame: Option<Sample>,
    field_mark_associations: Vec<(Vec3, Vec3)>,
    ball: Option<BallState>,
    errors: Vec<String>,
}

type SingleInput<T> = Input<Option<Arc<SampleRecord<T>>>>;

struct Observations {
    image: Option<(String, bool)>,
    presentation: Presentation,
    dimensions: SingleInput<FieldDimensions>,
    localization: Option<LocalizationInputs>,
    kinematics: Option<SingleInput<RobotKinematics>>,
    camera: Option<CameraInputs>,
    associations: Option<SingleInput<TimeWrapper<VisualLocalizationFrame>>>,
    ball: Option<SingleInput<Option<BallState>>>,
}

impl Observations {
    fn new(context: &impl ObservationContext, settings: &Settings) -> Result<Self> {
        let image = if settings.camera {
            let target = TargetIdentity::new(context.backend().namespace())?;
            let name = TopicReference::new(DEFAULT_IMAGE_TOPIC)?.resolve(&target)?;
            let nv12 = is_nv12(context, &name);
            Some((name, nv12))
        } else {
            None
        };
        let marks = settings.associations.then(associations).transpose()?;
        let dimensions = topic::<FieldDimensions>("field_dimensions").latched();
        let mut query = if settings.needs_pose() {
            let estimates = topic::<LocalizationEstimate>("localization/estimate")
                .timestamp(".time")?
                .source();
            let images = image
                .as_ref()
                .map(|(name, nv12)| image_source(name, *nv12))
                .transpose()?;
            match (images, marks.as_ref()) {
                (Some(images), Some(marks)) => {
                    frame(images).fallback(marks.source()).fallback(estimates)
                }
                (Some(images), None) => frame(images).fallback(estimates),
                (None, Some(marks)) => frame(marks.source()).fallback(estimates),
                (None, None) => frame(estimates),
            }
            .fallback_to_inputs()
            .max_lag(Duration::from_millis(500))
        } else {
            FrameQuery::from_inputs()
        };
        let localization = settings
            .needs_pose()
            .then(|| LocalizationInputs::new(&mut query))
            .transpose()?;
        let camera = settings.camera.then(|| CameraInputs::new(&mut query));
        let associations = marks.map(|marks| query.prefer(marks.exact()));
        let dimensions = query.include(dimensions.latest());
        let kinematics = settings.robot.then(|| {
            query.include(topic::<RobotKinematics>("robot_kinematics").nearest(Duration::MAX))
        });
        let ball = settings
            .ball
            .then(|| query.include(topic::<Option<BallState>>("ball_state").latest()));
        Ok(Self {
            image,
            presentation: Presentation::new(context, query)?,
            dimensions,
            localization,
            kinematics,
            camera,
            associations,
            ball,
        })
    }

    fn is_bound(&self, context: &impl ObservationContext) -> bool {
        self.presentation.is_bound(context)
            && self
                .image
                .as_ref()
                .is_none_or(|(topic, nv12)| is_nv12(context, topic) == *nv12)
    }

    fn update(&mut self, context: &impl ObservationContext) -> Result<Option<ViewerData>> {
        let Some(frame) = self.presentation.update(context)? else {
            return Ok(None);
        };
        let mut data = ViewerData {
            errors: frame.diagnostics().to_vec(),
            ..default()
        };
        let Some(primary) = frame.primary() else {
            return Ok(Some(data));
        };
        let localization = self
            .localization
            .as_ref()
            .and_then(|inputs| data.optional("Localization", inputs.get_with_status(&frame)));
        data.localization = localization.as_ref().map(|(pose, _)| *pose);
        data.field_dimensions = data.optional("Field dimensions", frame.get(self.dimensions));
        if let Some(input) = self.kinematics {
            data.robot_kinematics = data.optional("Robot kinematics", frame.get(input));
        }
        if let Some(camera) = &self.camera
            && self
                .image
                .as_ref()
                .is_some_and(|(topic, _)| *topic == primary.topic.name)
        {
            data.camera_frame = Some(primary.clone());
            data.camera_geometry = data.optional("Camera", camera.get(&frame));
        }
        if let (Some(input), Some((pose, status))) = (self.associations, localization)
            && let Some(marks) = data.optional("Associations", frame.get(input))
            && marks.value.inner.epoch == status.value.epoch
            && marks.value.inner.generation == status.value.generation
        {
            data.field_mark_associations = associations::project(&marks.value.inner, pose);
        }
        if let Some(input) = self.ball {
            data.ball = data
                .optional("Ball", frame.get(input))
                .and_then(|record| record.value);
        }
        Ok(Some(data))
    }
}

impl ViewerData {
    fn optional<T>(
        &mut self,
        label: &str,
        result: Result<Option<T>, impl std::fmt::Display>,
    ) -> Option<T> {
        match result {
            Ok(value) => value,
            Err(error) => {
                self.errors.push(format!("{label}: {error}"));
                None
            }
        }
    }
}

#[derive(Default, Reflect, GizmoConfigGroup)]
struct MapGizmos;

fn setup_map_gizmos(app: &mut App) {
    let mut config = GizmoConfig::default();
    config.line.width = 1.0;
    app.insert_gizmo_config(MapGizmos, config);
}

pub struct Map3DPanel {
    settings: Settings,
    widget: Option<BevyWidget>,
    observations: Option<Observations>,
}

fn sync_observations(
    world: &mut World,
    observations: &mut Option<Observations>,
    settings: &Settings,
    context: &impl ObservationContext,
) -> Result<()> {
    let mut current = world.resource_mut::<Settings>();
    // Field visibility alone doesn't change the sources of a running scene.
    if current.field != settings.field && settings.has_dynamic_layers() {
        current.field = settings.field;
    }
    let changed = current.set_if_neq(settings.clone());
    if !settings.field && !settings.has_dynamic_layers() {
        if observations.take().is_some() || changed {
            world.insert_resource(ViewerData::default());
        }
        return Ok(());
    }
    let rebound = observations
        .as_ref()
        .is_some_and(|obs| !obs.is_bound(context));
    if rebound {
        world.insert_resource(ViewerData::default());
    } else if changed {
        world.resource_mut::<ViewerData>().errors.clear();
    }
    if observations.is_none() || rebound || changed {
        // Acquire shared feeds before releasing the previous observation.
        *observations = Some(Observations::new(context, settings).inspect_err(|_| {
            *observations = None;
        })?);
    }
    if let Some(obs) = observations
        && let Some(data) = obs.update(context)?
    {
        world.insert_resource(data);
    }
    Ok(())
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
                .add_plugins((setup_map_gizmos, field::plugin))
                .insert_resource(ViewerData::default())
                .insert_resource(settings.clone())
                .insert_resource(GlobalAmbientLight {
                    color: Color::WHITE,
                    brightness: 600.0,
                    ..default()
                })
                .add_systems(Startup, (robot::setup, camera::setup, ball::setup))
                .add_systems(
                    Update,
                    (
                        position_camera_once,
                        (robot::update, ball::update).run_if(
                            |data: Res<ViewerData>, settings: Res<Settings>| {
                                data.is_changed() || settings.is_changed()
                            },
                        ),
                        (camera::update_camera_image, camera::update_camera_viewport).chain(),
                        associations::update,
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
            ui.checkbox(&mut self.settings.robot, "Robot");
            ui.checkbox(&mut self.settings.camera, "Camera");
            ui.checkbox(&mut self.settings.associations, "Associations");
            ui.checkbox(&mut self.settings.ball, "Ball");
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
        let world = widget.bevy_app.world_mut();
        if let Err(error) =
            sync_observations(world, &mut self.observations, &self.settings, &context)
        {
            ui.colored_label(ui.visuals().error_fg_color, error.to_string());
        }
        for error in &world.resource::<ViewerData>().errors {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let response = ui.add(&mut *widget);
        if let Some(error) = camera::image_error(widget.bevy_app.world_mut()) {
            ui.new_child(UiBuilder::new().max_rect(response.rect))
                .colored_label(ui.visuals().error_fg_color, error);
        }
    }
}

fn position_camera_once(
    mut cameras: Query<(&mut Transform, &mut PanOrbitCamera), Added<PanOrbitCamera>>,
) {
    for (mut transform, mut camera) in &mut cameras {
        *transform = Transform::from_xyz(4.0, 6.0, 7.0).looking_at(Vec3::ZERO, Vec3::Y);
        camera.last_anchor_depth = -(transform.translation.length() as f64);
    }
}
