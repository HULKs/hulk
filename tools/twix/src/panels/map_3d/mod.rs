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
    SampleRecord, TargetIdentity,
    query::{
        Cursor, TimeEncoding, TimeProjection, decode_record,
        plan::{self, Expr, Frame, InputSpec, Sample, Selection, Source, State},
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
    localized_image::{CAMERA_GAP, camera_at, live_image, localization_at},
    map_observation::{DIMENSIONS, ESTIMATE, MapObservation, STATUS, base_inputs, input, source},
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
    robot_kinematics: Option<Arc<SampleRecord<TimeWrapper<RobotKinematics>>>>,
    camera_geometry: Option<CameraGeometry>,
    camera_frame: Option<Arc<SampleRecord<RosImage>>>,
    field_mark_associations: Option<Arc<SampleRecord<TimeWrapper<FieldMarkAssociations>>>>,
    ball: Option<BallState>,
}

#[derive(Default)]
struct Slots {
    kinematics: [usize; 2],
    geometry: Option<usize>,
    associations: Option<usize>,
    ball: Option<usize>,
}

fn camera_anchor(
    target: &TargetIdentity,
    live: bool,
    required: &[InputSpec],
    fallback: Expr<Option<Sample>>,
) -> Result<Expr<Option<Sample>>> {
    let images = Source::from(source::<RosImage>(
        target,
        "inputs/left_image",
        TimeProjection::field(".header.stamp", TimeEncoding::RosTime)?,
    )?);
    Ok(if live {
        live_image(&images, required, &[], fallback)
    } else {
        images.latest(plan::cursor()).or_else(fallback)
    })
}

struct Observations {
    settings: Settings,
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
        let target = TargetIdentity::new(context.backend().namespace())?;
        let payload_time = TimeProjection::field(".time", TimeEncoding::RosZTime)?;
        let (mut primary, mut inputs) = base_inputs(
            &target,
            &payload_time,
            Selection::Bracket {
                max_gap: Duration::from_secs(2),
            },
        )?;
        let live = Self::live(context);
        let kinematics = Source::from(source::<TimeWrapper<RobotKinematics>>(
            &target,
            "robot_kinematics",
            payload_time.clone(),
        )?);
        let kinematics = [
            Selection::latest(),
            Selection::After {
                count: NonZeroUsize::MIN,
            },
        ]
        .map(|selection| {
            let slot = inputs.len();
            inputs.push(InputSpec {
                source: kinematics.clone(),
                selection,
            });
            slot
        });
        let mut slots = Slots {
            kinematics,
            ..default()
        };
        if settings.camera || settings.associations {
            let geometry = InputSpec {
                source: source::<TimeWrapper<CameraGeometry>>(
                    &target,
                    "camera_geometry",
                    payload_time.clone(),
                )?
                .into(),
                selection: Selection::Bracket {
                    max_gap: CAMERA_GAP,
                },
            };
            if settings.camera {
                primary = camera_anchor(
                    &target,
                    live,
                    &[inputs[ESTIMATE].clone(), geometry.clone()],
                    primary,
                )?;
            }
            slots.geometry = Some(inputs.len());
            inputs.push(geometry);
        }
        if settings.associations {
            slots.associations = Some(inputs.len());
            inputs.push(InputSpec {
                source: source::<TimeWrapper<FieldMarkAssociations>>(
                    &target,
                    "field_mark_association/visual_localization",
                    payload_time,
                )?
                .into(),
                selection: Selection::Exact,
            });
        }
        if settings.ball {
            slots.ball = Some(inputs.len());
            inputs.push(InputSpec {
                source: source::<Option<BallState>>(
                    &target,
                    "ball_state",
                    TimeProjection::SourceTime,
                )?
                .into(),
                selection: Selection::latest(),
            });
        }
        Ok(Self {
            live,
            slots,
            settings: settings.clone(),
            frame: MapObservation::new(context, primary.attach(inputs))?,
        })
    }
}

impl ViewerData {
    fn from_frame(frame: &Frame, slots: &Slots) -> Result<Self> {
        let time = frame.primary.record.time;
        let status = input::<LocalizationStatus>(frame, STATUS)?;
        let status = status.last().map(|record| &record.value);
        let estimates = input::<types::localization::LocalizationEstimate>(frame, ESTIMATE)?;
        let frame_id = status
            .filter(|s| s.state == types::localization::LocalizationState::Tracking)
            .map(|s| (s.epoch, s.generation));
        let localization = localization_at(
            estimates
                .iter()
                .filter(|e| e.value.state == types::localization::LocalizationState::Tracking)
                .map(|e| &e.value),
            time,
            frame_id,
        )
        .map(|pose| pose.inverse());
        let mut candidates = slots.kinematics.map(|slot| match frame.inputs.get(slot) {
            Some(State::Ready(samples)) => samples.first(),
            _ => None,
        });
        // Stable ordering favors the preceding sample on ties.
        candidates.sort_by_key(|sample| sample.map(|sample| sample.record.time.abs_diff(time)));
        let robot_kinematics = candidates
            .into_iter()
            .flatten()
            .find_map(|sample| decode_record(&sample.record, &sample.topic).ok());
        let camera_geometry = slots
            .geometry
            .and_then(|slot| camera_at(frame.inputs.get(slot), time).ok().flatten());
        let field_mark_associations = slots.associations.and_then(|slot| {
            let status = status?;
            input::<TimeWrapper<FieldMarkAssociations>>(frame, slot)
                .ok()?
                .pop()
                .filter(|record| {
                    record.value.inner.epoch == status.epoch
                        && record.value.inner.generation == status.generation
                })
        });
        let ball = slots
            .ball
            .and_then(|slot| input::<Option<BallState>>(frame, slot).ok()?.last()?.value);
        let camera_frame: Option<Arc<SampleRecord<RosImage>>> =
            if frame.primary.topic.type_info == <RosImage as ros_z::Message>::type_info() {
                Some(decode_record(&frame.primary.record, &frame.primary.topic)?)
            } else {
                None
            };
        Ok(Self {
            field_dimensions: input::<FieldDimensions>(frame, DIMENSIONS)
                .unwrap_or_default()
                .pop(),
            localization,
            robot_kinematics,
            camera_geometry,
            camera_frame,
            field_mark_associations,
            ball,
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
                .add_systems(
                    Startup,
                    (
                        field::setup,
                        robot::setup,
                        camera::setup,
                        associations::setup,
                        ball::setup,
                    ),
                )
                .add_systems(
                    Update,
                    (
                        position_camera_once,
                        field::update,
                        robot::update,
                        (camera::update_camera_image, camera::update_camera_viewport).chain(),
                        associations::update,
                        ball::update,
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
                || observations.settings.camera != self.settings.camera
                || observations.settings.associations != self.settings.associations
                || observations.settings.ball != self.settings.ball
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
            let mut data = widget.bevy_app.world_mut().resource_mut::<ViewerData>();
            match observations.frame.update(
                data.bypass_change_detection(),
                observations.live,
                |frame| ViewerData::from_frame(frame, &observations.slots),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::{
        map_observation::commit,
        tests::{sample, tracking_estimate, tracking_status},
    };
    use linear_algebra::{Isometry2, point};
    use ros_z::time::Time;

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
                State::Ready(vec![sample(
                    "/dimensions",
                    1,
                    0,
                    &FieldDimensions::SPL_2025,
                )]),
                State::Ready(vec![sample("/status", 2, time, &status)]),
                State::Ready(vec![sample("/estimate", 3, time, &estimate)]),
                State::Ready(vec![]),
                State::Ready(vec![]),
                State::Ready(vec![]),
                State::Ready(vec![sample("/ball", 4, time, &ball)]),
            ],
        }
    }

    #[test]
    fn seeks_replace_the_scene_only_with_a_resolved_frame() {
        let slots = Slots {
            kinematics: [3, 4],
            geometry: Some(5),
            associations: None,
            ball: Some(6),
        };
        let mut data = ViewerData::default();
        let mut cached = State::Pending;
        let mut apply = |data: &mut ViewerData, state| {
            commit(&mut cached, data, state, |frame| {
                ViewerData::from_frame(frame, &slots)
            })
        };
        let t = 1_000_000_000;
        for (before, after, expected) in [
            (Some(0), None, Some(0)),
            (None, Some(t + 1), Some(t + 1)),
            (Some(t - 1), Some(t + 2), Some(t - 1)),
            (Some(t - 2), Some(t + 1), Some(t + 1)),
            (Some(t - 1), Some(t + 1), Some(t - 1)),
            (Some(t), Some(t + 1), Some(t + 1)),
            (None, None, None),
        ] {
            let mut first = frame(t, 3.0);
            for (slot, time) in slots.kinematics.into_iter().zip([before, after]) {
                if let Some(time) = time {
                    let value = TimeWrapper {
                        time: Time::from_nanos(time),
                        inner: RobotKinematics::default(),
                    };
                    let mut raw = sample("/robot_kinematics", time as u64, time, &value);
                    if time == t {
                        Arc::get_mut(&mut raw.record).unwrap().data = Default::default();
                    }
                    first.inputs[slot] = State::Ready(vec![raw]);
                }
            }
            assert!(apply(&mut data, State::Ready(Some(first))).unwrap());
            assert_eq!(
                data.robot_kinematics
                    .as_ref()
                    .map(|record| record.value.time),
                expected.map(Time::from_nanos)
            );
        }
        assert!(!apply(&mut data, State::Ready(Some(frame(t, 3.0)))).unwrap());
        let previous_image = data.camera_frame.as_ref().unwrap().clone();
        let mut incomplete = frame(10, 1.0);
        incomplete.inputs[ESTIMATE] = State::Pending;
        for (state, fails) in [
            (State::Pending, false),
            (State::Failed("query failed".into()), true),
            (State::Ready(Some(incomplete)), true),
        ] {
            assert_eq!(apply(&mut data, state).is_err(), fails);
            assert_eq!(data.localization.unwrap().inner.translation.x, 3.0);
            assert_eq!(data.ball.unwrap().ball_in_field.x(), 3.0);
            assert!(Arc::ptr_eq(
                &previous_image,
                data.camera_frame.as_ref().unwrap()
            ));
        }
        assert!(!apply(&mut data, State::Ready(Some(frame(t, 3.0)))).unwrap());
        assert!(apply(&mut data, State::Ready(Some(frame(10, 1.0)))).unwrap());
        assert!(data.robot_kinematics.is_none());
        assert_eq!(data.localization.unwrap().inner.translation.x, 1.0);
        assert_eq!(data.ball.unwrap().ball_in_field.x(), 1.0);
        assert_eq!(
            data.camera_frame.as_ref().unwrap().effective_time,
            Time::from_nanos(10)
        );
        let mut without_pose = frame(20, 2.0);
        without_pose.inputs[ESTIMATE] = State::Ready(vec![]);
        apply(&mut data, State::Ready(Some(without_pose))).unwrap();
        assert!(data.localization.is_none());

        assert!(apply(&mut data, State::Ready(None)).unwrap());
        assert!(!apply(&mut data, State::Ready(None)).unwrap());
        assert!(data.camera_frame.is_none());
    }
}
