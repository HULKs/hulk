use std::{num::NonZeroUsize, sync::Arc, time::Duration};

use bevy::{camera_controller::pan_orbit_camera::prelude::PanOrbitCamera, prelude::*};
use color_eyre::Result;
use coordinate_systems::{Field, Robot};
use eframe::egui::{Ui, UiBuilder};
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
    field_dimensions::FieldDimensions, localization::LocalizationStatus, time_wrapper::TimeWrapper,
    visual_localization::VisualLocalizationFrame as FieldMarkAssociations, world_state::BallState,
};

use super::{
    camera::{RobotCamera, camera_inputs, robot_camera_at},
    localized_image::{CAMERA_GAP, POSE_WINDOW, associations_input, localization_at},
    map_observation::{DIMENSIONS, ESTIMATE, MapObservation, STATUS, base_inputs, input, samples},
    sample::source,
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
    robot_kinematics: Option<Arc<SampleRecord<RobotKinematics>>>,
    camera_geometry: Option<RobotCamera>,
    camera_frame: Option<Sample>,
    field_mark_associations: Option<Arc<SampleRecord<TimeWrapper<FieldMarkAssociations>>>>,
    ball: Option<BallState>,
}

struct Slots {
    kinematics: [usize; 2],
    geometry: Option<[usize; 2]>,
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
        let before = InputSpec {
            source: source::<RobotKinematics>("robot_kinematics", TimeProjection::SourceTime)
                .into(),
            selection: Selection::latest(),
        };
        let after = InputSpec {
            source: before.source.clone(),
            selection: Selection::After {
                count: NonZeroUsize::MIN,
            },
        };
        let kinematics = [before, after].map(|input| push(&mut inputs, input));
        let geometry = if settings.camera || settings.associations {
            let [calibration, kinematics] = camera_inputs(CAMERA_GAP);
            if settings.camera {
                primary = camera_anchor(
                    live,
                    &[
                        inputs[ESTIMATE].clone(),
                        calibration.clone(),
                        kinematics.clone(),
                    ],
                    primary,
                )?;
            }
            Some([calibration, kinematics].map(|input| push(&mut inputs, input)))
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
        let camera_geometry = slots.geometry.and_then(|[calibration, kinematics]| {
            robot_camera_at(
                samples(frame, calibration).ok()?,
                samples(frame, kinematics).ok()?,
                time,
                CAMERA_GAP,
            )
            .ok()?
        });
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::{
        map_observation::DisplayedFrame,
        tests::{sample, tracking_estimate, tracking_status},
    };
    use linear_algebra::{Isometry2, point};
    use ros_z::time::Time;
    use ros_z_debug::query::plan::{State, Value as PlanValue};

    fn frame(time: i64, x: f64) -> Frame {
        let estimate = tracking_estimate(time, x);
        let status = tracking_status(time);
        let ball = Some(BallState {
            ball_in_field: point![x as f32, 1.0],
            ..BallState::new_at_center(Isometry2::identity())
        });
        Frame {
            primary: sample("/image", time as u64, time, &RosImage::default()),
            inputs: vec![
                State::Ready(vec![]),
                State::Ready(vec![sample("/status", 2, time, &status)]),
                State::Ready(vec![sample("/estimate", 3, time, &estimate)]),
                State::Ready(vec![]),
                State::Ready(vec![]),
                State::Ready(vec![sample("/ball", 4, time, &ball)]),
            ],
        }
    }

    #[test]
    fn seeks_replace_the_scene_only_with_a_resolved_frame() -> Result<()> {
        let slots = Slots {
            kinematics: [3, 4],
            geometry: None,
            associations: None,
            ball: Some(5),
        };
        let mut cached = DisplayedFrame::default();
        let mut apply =
            |state| cached.update(&state, |frame| ViewerData::from_frame(frame, &slots));
        let ready = |frame| State::Ready(PlanValue::Frames(vec![frame]));
        let t = 1_000_000_000;
        let first = frame(t, 3.0);
        let at = |time| {
            let value = RobotKinematics::default();
            vec![sample("/robot_kinematics", time as u64, time, &value)]
        };
        let mut corrupt = at(t);
        Arc::get_mut(&mut corrupt[0].record).unwrap().data = Default::default();
        for (before, after, expected) in [
            (at(0), vec![], Some(0)),
            (vec![], at(t + 1), Some(t + 1)),
            (at(t - 1), at(t + 2), Some(t - 1)),
            (at(t - 2), at(t + 1), Some(t + 1)),
            (at(t - 1), at(t + 1), Some(t - 1)),
            (corrupt, at(t + 1), Some(t + 1)),
            (vec![], vec![], None),
        ] {
            let mut candidate = first.clone();
            candidate.inputs[3] = State::Ready(before);
            candidate.inputs[4] = State::Ready(after);
            let data = apply(ready(candidate))?.unwrap();
            let selected = data
                .robot_kinematics
                .as_ref()
                .map(|record| record.source_time);
            assert_eq!(selected, expected.map(Time::from_nanos));
        }
        assert!(apply(ready(first.clone()))?.is_none());
        assert!(apply(State::Pending)?.is_none());
        assert!(apply(State::Failed("query failed".into())).is_err());
        let next = frame(10, 1.0);
        let mut incomplete = next.clone();
        incomplete.inputs[ESTIMATE] = State::Pending;
        assert!(apply(ready(incomplete)).is_err());
        let mut malformed = next.clone();
        let mut status = samples(&next, STATUS)?[0].clone();
        Arc::make_mut(&mut status.record).data = Default::default();
        malformed.inputs[STATUS] = State::Ready(vec![status]);
        assert!(apply(ready(malformed)).is_err());
        assert!(apply(ready(first))?.is_none());
        let data = apply(ready(next.clone()))?.unwrap();
        assert!(data.robot_kinematics.is_none());
        assert_eq!(data.localization.unwrap().inner.translation.x, 1.0);
        assert_eq!(data.ball.unwrap().ball_in_field.x(), 1.0);
        assert!(Arc::ptr_eq(
            &data.camera_frame.unwrap().record,
            &next.primary.record
        ));
        let mut without_pose = frame(20, 2.0);
        without_pose.inputs[ESTIMATE] = State::Ready(vec![]);
        let data = apply(ready(without_pose))?.unwrap();
        assert!(data.localization.is_none());

        let empty = State::Ready(PlanValue::Frames(vec![]));
        assert!(apply(empty.clone())?.unwrap().camera_frame.is_none());
        assert!(apply(empty)?.is_none());
        Ok(())
    }
}
