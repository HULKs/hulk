use std::{num::NonZeroUsize, sync::Arc, time::Duration};

use bevy::{camera_controller::pan_orbit_camera::prelude::PanOrbitCamera, prelude::*};
use color_eyre::Result;
use coordinate_systems::{Field, Robot};
use eframe::egui::Ui;
use egui_bevy::BevyWidget;
use egui_material_icons::icons::ICON_MAP;
use kinematics::robot_kinematics::RobotKinematics;
use linear_algebra::Isometry3;
use ros_z_debug::{
    SampleRecord,
    query::{
        Cursor, TimeEncoding, TimeProjection, decode_record,
        plan::{self, Expr, Frame, InputSpec, Sample, Selection, Source},
    },
};
use ros2::sensor_msgs::image::Image as RosImage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use types::{
    camera_geometry::CameraGeometry, field_dimensions::FieldDimensions,
    localization::LocalizationStatus, time_wrapper::TimeWrapper,
    visual_localization::VisualLocalizationFrame as FieldMarkAssociations, world_state::BallState,
};

use super::{
    localized_image::{
        POSE_WINDOW, associations_input, camera_at, geometry_input, localization_at,
    },
    map_observation::{DIMENSIONS, ESTIMATE, MapObservation, STATUS, base_inputs, input, samples},
    sample::{source, timed_input},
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

#[derive(Default, Resource)]
struct ViewerData {
    field_dimensions: Option<Arc<SampleRecord<FieldDimensions>>>,
    localization: Option<Isometry3<Robot, Field>>,
    robot_kinematics: Option<Arc<SampleRecord<TimeWrapper<RobotKinematics>>>>,
    camera_geometry: Option<CameraGeometry>,
    camera_frame: Option<Sample>,
    field_mark_associations: Option<Arc<SampleRecord<TimeWrapper<FieldMarkAssociations>>>>,
    ball: Option<BallState>,
}

struct Slots {
    kinematics: [usize; 2],
    geometry: Option<usize>,
    associations: Option<usize>,
    ball: Option<usize>,
}

fn push(inputs: &mut Vec<InputSpec>, input: InputSpec) -> usize {
    let slot = inputs.len();
    inputs.push(input);
    slot
}

fn camera_anchor(
    live: bool,
    required: &[InputSpec],
    fallback: Expr<Option<Sample>>,
) -> Result<Expr<Option<Sample>>> {
    let images = Source::from(source::<RosImage>(
        "inputs/left_image",
        TimeProjection::field(".header.stamp", TimeEncoding::RosTime)?,
    ));
    let image = if live {
        let candidate = images.latest_within(plan::cursor(), Duration::from_millis(500), required);
        // Turn pending or failed inputs into a missing time so or_else can use the pose.
        images.exact(plan::available([candidate.effective_time()]).min())
    } else {
        images.latest(plan::cursor())
    };
    Ok(image.or_else(fallback))
}

struct Observations {
    camera: bool,
    slots: Slots,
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

    fn new(context: &impl ObservationContext, settings: &Settings) -> Result<Self> {
        let (mut primary, mut inputs) = base_inputs(POSE_WINDOW)?;
        let live = Self::live(context);
        let before =
            timed_input::<TimeWrapper<RobotKinematics>>("robot_kinematics", Selection::latest())?;
        let after = InputSpec {
            source: before.source.clone(),
            selection: Selection::After {
                count: NonZeroUsize::MIN,
            },
        };
        let kinematics = [before, after].map(|input| push(&mut inputs, input));
        let geometry = if settings.camera || settings.associations {
            let geometry = geometry_input()?;
            if settings.camera {
                primary =
                    camera_anchor(live, &[inputs[ESTIMATE].clone(), geometry.clone()], primary)?;
            }
            Some(push(&mut inputs, geometry))
        } else {
            None
        };
        let associations = if settings.associations {
            Some(push(&mut inputs, associations_input()?))
        } else {
            None
        };
        let ball = if settings.ball {
            let source = source::<Option<BallState>>("ball_state", TimeProjection::SourceTime);
            Some(push(
                &mut inputs,
                InputSpec {
                    source: source.into(),
                    selection: Selection::latest(),
                },
            ))
        } else {
            None
        };
        Ok(Self {
            live,
            slots: Slots {
                kinematics,
                geometry,
                associations,
                ball,
            },
            camera: settings.camera,
            frame: MapObservation::new(context, primary.attach(inputs))?,
        })
    }
}

impl ViewerData {
    fn from_frame(frame: &Frame, slots: &Slots) -> Result<Self> {
        let time = frame.primary.record.time;
        let status = input::<LocalizationStatus>(frame, STATUS)?;
        let status = status.as_ref().map(|record| &record.value);
        let poses = samples(frame, ESTIMATE)?;
        let localization = match status {
            Some(status) => localization_at(poses, time, status)?,
            None => None,
        };
        let mut candidates = slots
            .kinematics
            .map(|slot| samples(frame, slot).ok()?.first());
        // Stable ordering favors the preceding sample on ties.
        candidates.sort_by_key(|sample| sample.map(|sample| sample.record.time.abs_diff(time)));
        let robot_kinematics = candidates
            .into_iter()
            .flatten()
            .find_map(|sample| decode_record(&sample.record, &sample.topic).ok());
        let camera_geometry = slots
            .geometry
            .and_then(|slot| camera_at(samples(frame, slot).ok()?, time).ok()?);
        let field_mark_associations = slots.associations.and_then(|slot| {
            let status = status?;
            input::<TimeWrapper<FieldMarkAssociations>>(frame, slot)
                .ok()?
                .filter(|record| {
                    record.value.inner.epoch == status.epoch
                        && record.value.inner.generation == status.generation
                })
        });
        let ball = slots
            .ball
            .and_then(|slot| input::<Option<BallState>>(frame, slot).unwrap_or_default())
            .and_then(|record| record.value);
        let camera_frame = (frame.primary.topic.type_info
            == <RosImage as ros_z::Message>::type_info())
        .then(|| frame.primary.clone());
        Ok(Self {
            field_dimensions: input(frame, DIMENSIONS).unwrap_or_default(),
            localization,
            robot_kinematics,
            camera_geometry,
            camera_frame,
            field_mark_associations,
            ball,
        })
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
                .add_plugins(setup_map_gizmos)
                .insert_resource(ViewerData::default())
                .insert_resource(settings.clone())
                .insert_resource(GlobalAmbientLight {
                    color: Color::WHITE,
                    brightness: 600.0,
                    ..default()
                })
                .add_systems(
                    Startup,
                    (field::setup, robot::setup, camera::setup, ball::setup),
                )
                .add_systems(
                    Update,
                    (
                        position_camera_once,
                        (field::update, robot::update, ball::update).run_if(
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
            binding_changed
                || observations.camera != self.settings.camera
                || observations.slots.associations.is_some() != self.settings.associations
                || observations.slots.ball.is_some() != self.settings.ball
                || observations.live != Observations::live(&context)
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
            match observations.frame.update(observations.live, |frame| {
                ViewerData::from_frame(frame, &observations.slots)
            }) {
                Ok(Some(data)) => widget.bevy_app.world_mut().insert_resource(data),
                Ok(None) => {}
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
    mut cameras: Query<(&mut Transform, &mut PanOrbitCamera), Added<PanOrbitCamera>>,
) {
    for (mut transform, mut camera) in &mut cameras {
        *transform = Transform::from_xyz(4.0, 6.0, 7.0).looking_at(Vec3::ZERO, Vec3::Y);
        camera.last_anchor_depth = -(transform.translation.length() as f64);
    }
}
