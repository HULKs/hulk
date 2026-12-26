//! Synthetic camera observations, generated from physical scene geometry.
use crate::{
    bevy_mujoco::MujocoWorld,
    profiles::Profile,
    reference::Reference,
    robot_io::{Data, HeadCamera, Observation},
};
use color_eyre::Result;
use coordinate_systems::Pixel;
use geometry::rectangle::Rectangle;
use linear_algebra::{Point2, point};
use nalgebra::{Isometry3, Point3};
use ros_z::{prelude::*, time::Time};
use ros2::{sensor_msgs::camera_info::CameraInfo, std_msgs::header::Header};
use serde::{Deserialize, Serialize};
use types::{
    bounding_box::BoundingBox,
    field_dimensions::{FieldDimensions, Half, Side},
    object_detection::{Object, RobocupObjectLabel as Label},
    time_wrapper::TimeWrapper,
    visual_odometry::{VisualOdometer, VisualOdometryDelta},
};

use rand::{Rng, SeedableRng, rngs::StdRng};
use rand_distr::{Distribution, StandardNormal};

#[derive(Clone, Debug, Default, Serialize, Deserialize, ros_z::Message)]
#[serde(default, deny_unknown_fields)]
pub struct ObservationParameters {
    pub pixel_noise_std_dev: f32,
    pub detection_dropout_probability: f32,
    pub seed: u64,
}
impl ObservationParameters {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if !self.pixel_noise_std_dev.is_finite()
            || !(0.0..=1000.0).contains(&self.pixel_noise_std_dev)
        {
            return Err("pixel noise standard deviation must be between 0 and 1000 pixels".into());
        }
        if !(0.0..=1.0).contains(&self.detection_dropout_probability) {
            return Err("detection dropout probability must be between 0 and 1".into());
        }
        Ok(())
    }
}
pub(crate) struct ObservationNoise {
    seed: u64,
    rng: StdRng,
}
impl Default for ObservationNoise {
    fn default() -> Self {
        Self {
            seed: 0,
            rng: StdRng::seed_from_u64(0),
        }
    }
}

// Dense synthetic views can exhaust the global associator's triplet search.
// Keep all goalposts and the largest projected field markings. Balls, robots
// and the complete ground-truth stream are independent of this limit.
fn select_landmarks(objects: &mut Vec<Object<Label>>) {
    const MAX_LANDMARKS: usize = 8;
    let other_objects = objects
        .iter()
        .filter(|o| matches!(o.label, Label::Ball | Label::Robot))
        .count();
    let limit = other_objects + MAX_LANDMARKS;
    if objects.len() <= limit {
        return;
    }
    let priority = |object: &Object<Label>| match object.label {
        Label::Ball | Label::Robot | Label::GoalPost => f32::INFINITY,
        _ => object.bounding_box.area.max.x() - object.bounding_box.area.min.x(),
    };
    objects.sort_by(|a, b| priority(b).total_cmp(&priority(a)));
    objects.truncate(limit);
}

impl ObservationNoise {
    /// Sample only the measurement. Truth, robot attributes and the underlying
    /// scene stay intact, even when the object drops out of this camera frame.
    pub(crate) fn measure(
        &mut self,
        mut object: Object<Label>,
        parameters: &ObservationParameters,
    ) -> Option<Object<Label>> {
        if self.seed != parameters.seed {
            self.seed = parameters.seed;
            self.rng = StdRng::seed_from_u64(self.seed);
        }
        if parameters.detection_dropout_probability == 0. && parameters.pixel_noise_std_dev == 0. {
            return Some(object);
        }
        if self.rng.random::<f32>() < parameters.detection_dropout_probability {
            return None;
        }
        let x: f32 = StandardNormal.sample(&mut self.rng);
        let y: f32 = StandardNormal.sample(&mut self.rng);
        let offset = linear_algebra::vector![x, y] * parameters.pixel_noise_std_dev;
        object.bounding_box.area.min += offset;
        object.bounding_box.area.max += offset;
        Some(object)
    }

    pub(crate) fn apply(
        &mut self,
        objects: &[Object<Label>],
        parameters: &ObservationParameters,
    ) -> Vec<Object<Label>> {
        objects
            .iter()
            .filter_map(|&object| self.measure(object, parameters))
            .collect()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, ros_z::Message)]
pub(crate) struct Ball {
    pub id: u64,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
}

pub(crate) fn balls(world: &MujocoWorld) -> Vec<Ball> {
    let data = world.data();
    world
        .balls
        .iter()
        .filter_map(|entity| {
            let body = data.body(&format!("object_{}_ball", entity.to_bits()))?;
            let joint = data.joint(&format!("object_{}_ball_free_joint", entity.to_bits()))?;
            let p = body.view(data).xpos;
            let v = joint.view(data).qvel;
            Some(Ball {
                id: entity.to_bits(),
                position: [p[0], p[1], p[2]],
                velocity: [v[0], v[1], v[2]],
            })
        })
        .collect()
}

#[derive(Clone)]
pub(crate) struct Frame {
    pub time: Time,
    pub sequence: u64,
    pub epoch: u64,
    pub sample: Observation,
    pub balls: Vec<Ball>,
    pub robots: Vec<RobotTarget>,
    pub detections: Option<Vec<Object<Label>>>,
    pub field: FieldDimensions,
}

#[cfg(all(unix, feature = "external"))]
pub(crate) struct WorldSnapshot {
    pub ball: Option<Ball>,
    pub players: Vec<WorldPlayer>,
}

#[cfg(all(unix, feature = "external"))]
pub(crate) struct WorldPlayer {
    pub id: crate::RobotId,
    pub ground_position: nalgebra::Vector2<f32>,
    pub trunk_rotation: nalgebra::UnitQuaternion<f32>,
}

pub(crate) struct CameraScene<'a> {
    #[cfg(all(unix, feature = "external"))]
    pub observations: &'a ObservationParameters,
    pub viewer: crate::RobotId,
    pub data: &'a Data,
    pub sample: &'a Observation,
    pub field: &'a crate::FieldConfiguration,
    pub balls: &'a [Ball],
    pub players: &'a [(crate::RobotId, RobotTarget)],
}

impl CameraScene<'_> {
    pub fn others(&self) -> impl Iterator<Item = &RobotTarget> {
        self.players
            .iter()
            .filter(|(id, _)| *id != self.viewer)
            .map(|(_, target)| target)
    }

    pub fn detections(&self) -> Vec<Detection> {
        detect_scene(
            self.data,
            self.sample,
            self.balls,
            &self.field.dimensions,
            self.others(),
            self.field.goal_height,
        )
    }
}

/// All cameras use the same physical anchor and pose, independent of the player stack.
#[derive(Clone)]
pub(crate) struct RobotTarget {
    pub ground: Point3<f32>,
    pub fallen: bool,
    #[cfg_attr(not(all(unix, feature = "external")), allow(dead_code))]
    pub jersey: hsl_network_messages::TeamColor,
}

impl RobotTarget {
    pub fn new(body: &Observation, jersey: hsl_network_messages::TeamColor) -> Self {
        Self {
            ground: body.ground_to_world.translation.vector.into(),
            fallen: (body.robot_to_world.rotation * nalgebra::Vector3::z()).z
                < std::f32::consts::FRAC_1_SQRT_2,
            jersey,
        }
    }
}

pub(crate) struct Detection {
    pub object: Object<Label>,
    pub robot: Option<RobotTarget>,
}

pub(crate) fn native(detections: Vec<Detection>) -> Vec<Object<Label>> {
    detections.into_iter().map(|d| d.object).collect()
}

#[cfg(test)]
pub(crate) fn detect(
    data: &mut Data,
    sample: &Observation,
    balls: &[Ball],
    field: &FieldDimensions,
) -> Vec<Object<Label>> {
    native(detect_scene(
        data,
        sample,
        balls,
        field,
        &[],
        crate::scene::goal::GOAL_HEIGHT as f32,
    ))
}

fn visible(data: &Data, sample: &Observation, position: Point3<f32>, tolerance: f32) -> bool {
    let origin = sample.camera_to_world.translation.vector.cast::<f64>();
    let offset = position.coords.cast::<f64>() - origin;
    let distance = offset.norm();
    if distance < 0.01 {
        return false;
    }
    let direction = offset / distance;
    // The collision mesh is a solid camera housing with no lens aperture.
    let mut geom = -1;
    // mj_ray reads both model and data. Each query owns its output and may
    // run alongside other queries while physics holds the world unchanged.
    let hit = unsafe {
        mujoco_rs::mujoco_c::mj_ray(
            data.model().ffi(),
            data.ffi(),
            origin.as_ref(),
            direction.as_ref(),
            std::ptr::null(),
            true,
            sample.camera_housing as i32,
            &mut geom,
            std::ptr::null_mut(),
        )
    };
    hit < 0.0 || hit + f64::from(tolerance) >= distance
}

pub(crate) fn detect_scene<'a>(
    data: &Data,
    sample: &Observation,
    balls: &[Ball],
    field: &FieldDimensions,
    robots: impl IntoIterator<Item = &'a RobotTarget>,
    goal_height: f32,
) -> Vec<Detection> {
    let mut output = Vec::new();
    let world_to_camera = sample.camera_to_world.inverse();
    let project = |position: Point3<f32>| -> Option<(Point2<Pixel>, f32)> {
        let camera = world_to_camera * position;
        if camera.z <= 0.01 {
            return None;
        }
        let pixel = sample
            .head_to_pixel
            .intrinsic
            .project(linear_algebra::Vector3::wrap(camera.coords))
            .ok()?;
        (pixel.x() >= 0.0
            && pixel.y() >= 0.0
            && pixel.x() < sample.image_size.x()
            && pixel.y() < sample.image_size.y())
        .then_some((pixel, camera.z))
    };
    let visible = |p, t| visible(data, sample, p, t);
    let bbox = |label, min, max| Detection {
        robot: None,
        object: Object {
            label,
            bounding_box: BoundingBox {
                area: Rectangle { min, max },
                confidence: 1.0,
            },
        },
    };
    for ball in balls {
        let position = Point3::from(ball.position.map(|v| v as f32));
        if let Some((pixel, depth)) = project(position) {
            if !visible(position, field.ball_radius + 0.005) {
                continue;
            }
            let radius = sample.head_to_pixel.intrinsic.focals.x * field.ball_radius / depth;
            // Keep the true center even when the silhouette crosses the image edge.
            output.push(bbox(
                Label::Ball,
                point![pixel.x() - radius, pixel.y() - radius],
                point![pixel.x() + radius, pixel.y() + radius],
            ));
        }
    }
    for robot in robots {
        let foot = robot.ground;
        let (height, half_width) = if robot.fallen {
            (0.29, 0.42)
        } else {
            (0.95, 0.22)
        };
        let Some((bottom, depth)) = project(foot) else {
            continue;
        };
        let top = world_to_camera * (foot + nalgebra::vector![0.0, 0.0, height]);
        if top.z <= 0.01 {
            continue;
        }
        let center = foot + nalgebra::vector![0.0, 0.0, height * 0.5];
        if !visible(center, half_width + 0.03) {
            continue;
        }
        let Ok(top) = sample
            .head_to_pixel
            .intrinsic
            .project(linear_algebra::Vector3::wrap(top.coords))
        else {
            continue;
        };
        let radius = sample.head_to_pixel.intrinsic.focals.x * half_width / depth;
        let mut detection = bbox(
            Label::Robot,
            point![bottom.x() - radius, top.y().min(bottom.y() - 1.)],
            point![bottom.x() + radius, bottom.y()],
        );
        detection.robot = Some(robot.clone());
        output.push(detection);
    }
    for (label, point) in landmarks(field) {
        let position = nalgebra::point![point.x(), point.y(), 0.0];
        let Some((pixel, depth)) = project(position) else {
            continue;
        };
        if !visible(
            position,
            if label == Label::GoalPost {
                field.goal_post_diameter
            } else {
                0.01
            },
        ) {
            continue;
        }
        if label == Label::GoalPost {
            let top = world_to_camera * nalgebra::point![point.x(), point.y(), goal_height];
            if top.z <= 0.01 {
                continue;
            }
            let Ok(top_pixel) = sample
                .head_to_pixel
                .intrinsic
                .project(linear_algebra::Vector3::wrap(top.coords))
            else {
                continue;
            };
            let radius =
                sample.head_to_pixel.intrinsic.focals.x * field.goal_post_diameter / (2.0 * depth);
            // Consumers use bottom-center as the footpoint. Do not move it by clipping.
            output.push(bbox(
                label,
                point![pixel.x() - radius, top_pixel.y().min(pixel.y() - 1.0)],
                point![pixel.x() + radius, pixel.y()],
            ));
        } else {
            let radius =
                (sample.head_to_pixel.intrinsic.focals.x * field.line_width / depth).max(1.0);
            output.push(bbox(
                label,
                point![pixel.x() - radius, pixel.y() - radius],
                point![pixel.x() + radius, pixel.y() + radius],
            ));
        }
    }
    output
}

fn landmarks(field: &FieldDimensions) -> Vec<(Label, Point2<coordinate_systems::Field>)> {
    let mut points = vec![(Label::XSpot, field.center())];
    for side in [Side::Left, Side::Right] {
        points.extend([
            (Label::TSpot, field.t_crossing(side)),
            (Label::XSpot, field.x_crossing(side)),
        ]);
        for half in [Half::Own, Half::Opponent] {
            points.extend([
                (Label::GoalPost, field.goal_post(half, side)),
                (Label::LSpot, field.corner(half, side)),
                (Label::LSpot, field.goal_box_corner(half, side)),
                (Label::LSpot, field.penalty_box_corner(half, side)),
                (
                    Label::TSpot,
                    field.goal_box_goal_line_intersection(half, side),
                ),
                (
                    Label::TSpot,
                    field.penalty_box_goal_line_intersection(half, side),
                ),
            ]);
        }
    }
    for half in [Half::Own, Half::Opponent] {
        points.push((Label::PenaltySpot, field.penalty_spot(half)));
    }
    points
}

pub(crate) fn camera_info(sample: &Observation, time: Time) -> CameraInfo {
    let intrinsics = sample.head_to_pixel.intrinsic;
    let (fx, fy, cx, cy) = (
        f64::from(intrinsics.focals.x),
        f64::from(intrinsics.focals.y),
        f64::from(intrinsics.optical_center.x()),
        f64::from(intrinsics.optical_center.y()),
    );
    CameraInfo {
        header: Header {
            stamp: time.to_wallclock().into(),
            frame_id: "left_camera_optical".into(),
        },
        width: sample.image_size.x() as u32,
        height: sample.image_size.y() as u32,
        distortion_model: "plumb_bob".into(),
        d: vec![0.0; 5],
        k: [fx, 0.0, cx, 0.0, fy, cy, 0.0, 0.0, 1.0],
        r: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        p: [fx, 0.0, cx, 0.0, 0.0, fy, cy, 0.0, 0.0, 0.0, 1.0, 0.0],
        ..Default::default()
    }
}

#[derive(Default)]
struct CameraMotion {
    previous: Option<(u64, Time, Isometry3<f32>)>,
    origin: Isometry3<f32>,
}
impl CameraMotion {
    fn observe(&mut self, epoch: u64, time: Time, camera: Isometry3<f32>) -> VisualOdometer {
        let delta = self
            .previous
            .filter(|(old_epoch, old_time, _)| *old_epoch == epoch && *old_time < time)
            .map(|(_, previous_time, previous)| VisualOdometryDelta {
                previous_time,
                current_left_camera_to_previous_left_camera: previous.inverse() * camera,
            });
        if delta.is_none() {
            self.origin = camera;
        }
        self.previous = Some((epoch, time, camera));
        VisualOdometer {
            delta,
            time,
            epoch,
            current_left_camera_to_visual_odometer: self.origin.inverse() * camera,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, ros_z::Message)]
pub(crate) struct FrameTiming {
    pub captured: Time,
    pub published: Time,
    pub skipped_frames: u64,
}

pub(crate) fn retained_qos() -> QosProfile {
    QosProfile {
        durability: ros_z::qos::QosDurability::TransientLocal,
        history: ros_z::qos::QosHistory::from_depth(1),
        ..Default::default()
    }
}

pub(crate) struct CameraInputs {
    timing: Publisher<FrameTiming>,
    clock: ros_z::time::Clock,
    last_sequence: u64,
    skipped_frames: u64,
    info: Publisher<CameraInfo>,
    truth: Publisher<HeadCamera>,
    substitute: Option<Publisher<HeadCamera>>,
    calibration_epoch: Option<u64>,
    balls: Reference<TimeWrapper<Vec<Ball>>>,
    detections: Reference<Vec<Object<Label>>>,
    odometer: Reference<VisualOdometer>,
    motion: CameraMotion,
    parameters: ros_z::parameter::NodeParameters<crate::parameters::SimulatorParameters>,
    noise: ObservationNoise,
    localization: bool,
}
impl CameraInputs {
    pub async fn new(
        node: &Node,
        profile: Profile,
        parameters: ros_z::parameter::NodeParameters<crate::parameters::SimulatorParameters>,
    ) -> Result<Self> {
        Ok(Self {
            timing: node.publisher("diagnostics/camera_frames").build().await?,
            clock: node.clock().clone(),
            last_sequence: 0,
            skipped_frames: 0,
            info: node
                .publisher("inputs/camera_info")
                .qos(retained_qos())
                .build()
                .await?,
            truth: node
                .publisher("ground_truth/head_to_left_camera_pixel")
                .qos(retained_qos())
                .build()
                .await?,
            substitute: if profile.publishes("head_to_left_camera_pixel") {
                Some(
                    node.publisher("head_to_left_camera_pixel")
                        .qos(retained_qos())
                        .build()
                        .await?,
                )
            } else {
                None
            },
            calibration_epoch: None,
            balls: Reference::new(node, "balls", profile).await?,
            detections: Reference::announced(node, "detected_objects", profile).await?,
            odometer: Reference::announced(
                node,
                "visual_odometry/current_left_camera_to_visual_odometer",
                profile,
            )
            .await?,
            motion: CameraMotion::default(),
            parameters,
            noise: ObservationNoise::default(),
            localization: profile.localization(),
        })
    }
    pub fn detection_demand(&self) -> crate::demand::Demand {
        self.detections.demand()
    }
    pub async fn publish(&mut self, frame: &Frame) -> Result<()> {
        let time = frame.time;
        // The mount is rigid. Retain calibration for late consumers and refresh after resets.
        if self.calibration_epoch != Some(frame.epoch) {
            self.info
                .publish(time, &camera_info(&frame.sample, time))
                .await?;
            self.truth
                .publish(time, &frame.sample.head_to_pixel)
                .await?;
            if let Some(camera) = &self.substitute {
                camera.publish(time, &frame.sample.head_to_pixel).await?;
            }
            self.calibration_epoch = Some(frame.epoch);
        }
        self.balls
            .publish(
                &TimeWrapper {
                    time,
                    inner: frame.balls.clone(),
                },
                time,
            )
            .await?;
        if let Some(detections) = &frame.detections
            && self.detections.needed()
        {
            let mut observed = self
                .noise
                .apply(detections, &self.parameters.snapshot().typed().observations);
            if self.localization {
                select_landmarks(&mut observed);
            }
            self.detections
                .publish_observed(detections, &observed, time)
                .await?;
        }
        let odometer = self
            .motion
            .observe(frame.epoch, time, frame.sample.camera_to_world);
        self.odometer.publish(&odometer, time).await?;
        self.skipped_frames += frame.sequence.saturating_sub(self.last_sequence + 1);
        self.last_sequence = frame.sequence;
        self.timing
            .publish(
                self.clock.now(),
                &FrameTiming {
                    captured: time,
                    published: self.clock.now(),
                    skipped_frames: self.skipped_frames,
                },
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robot_io::{RobotBinding, tests::model};

    #[test]
    fn concurrent_visibility_queries_match_serial_results() {
        let data = model();
        let sample = RobotBinding::new(&data, "").unwrap().observe(&data);
        let robots =
            [sample.camera_to_world * nalgebra::point![0.0, 0.0, 2.0]].map(|p| RobotTarget {
                ground: p,
                fallen: false,
                jersey: hsl_network_messages::TeamColor::Red,
            });
        let query = || {
            serde_json::to_value(native(detect_scene(
                &data,
                &sample,
                &[],
                &FieldDimensions::SPL_2025,
                &robots,
                crate::scene::goal::GOAL_HEIGHT as f32,
            )))
            .unwrap()
        };
        let expected = query();
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        for _ in 0..20 {
                            assert_eq!(query(), expected);
                        }
                    })
                })
                .collect();
            for worker in workers {
                worker.join().unwrap();
            }
        });
    }

    #[test]
    fn robot_detections_keep_visible_boxes_and_reject_off_camera_targets() {
        let data = model();
        let sample = RobotBinding::new(&data, "").unwrap().observe(&data);
        let visible = sample.camera_to_world * nalgebra::point![0.0, 0.0, 2.0];
        let behind = sample.camera_to_world * nalgebra::point![0.0, 0.0, -2.0];
        let outside = sample.camera_to_world * nalgebra::point![20.0, 0.0, 2.0];
        let robots = [visible, behind, outside].map(|p| RobotTarget {
            ground: p,
            fallen: false,
            jersey: hsl_network_messages::TeamColor::Red,
        });
        let detections = native(detect_scene(
            &data,
            &sample,
            &[],
            &FieldDimensions::SPL_2025,
            &robots,
            crate::scene::goal::GOAL_HEIGHT as f32,
        ));
        let robots: Vec<_> = detections
            .iter()
            .filter(|o| o.label == Label::Robot)
            .collect();
        assert_eq!(robots.len(), 1);
        let area = robots[0].bounding_box.area;
        assert!(((area.min.x() + area.max.x()) / 2.0 - 320.0).abs() < 0.001);
        assert!((area.max.y() - 272.0).abs() < 0.001);
        assert!(area.min.y() < area.max.y());
    }

    #[test]
    fn fallen_robot_boxes_widen_and_shorten_around_the_same_ground_anchor() {
        let data = model();
        let sample = RobotBinding::new(&data, "").unwrap().observe(&data);
        let mut target = sample.clone();
        target.ground_to_world.translation.vector =
            (sample.camera_to_world * nalgebra::point![0.0, 0.0, 2.0]).coords;
        let area = |roll| {
            let mut body = target.clone();
            body.robot_to_world.rotation =
                nalgebra::UnitQuaternion::from_euler_angles(roll, 0., 0.);
            native(detect_scene(
                &data,
                &sample,
                &[],
                &FieldDimensions::SPL_2025,
                &[RobotTarget::new(
                    &body,
                    hsl_network_messages::TeamColor::Red,
                )],
                crate::scene::goal::GOAL_HEIGHT as f32,
            ))
            .into_iter()
            .find(|o| o.label == Label::Robot)
            .unwrap()
            .bounding_box
            .area
        };
        let standing = area(0.);
        let fallen = area(std::f32::consts::FRAC_PI_2);
        assert!(fallen.min.x() < standing.min.x() && fallen.max.x() > standing.max.x());
        assert!(fallen.min.y() > standing.min.y());
        assert_eq!(fallen.max.y(), standing.max.y());
    }

    #[test]
    fn camera_info_and_ball_detection_use_the_physical_optical_frame() {
        let mut data = model();
        let sample = RobotBinding::new(&data, "").unwrap().observe(&data);
        let info = camera_info(&sample, Time::from_nanos(42));
        assert_eq!(
            projection::Pinhole::try_from(&info).unwrap(),
            sample.head_to_pixel.intrinsic
        );
        let center = sample.camera_to_world * nalgebra::point![0.0, 0.0, 2.0];
        let behind = sample.camera_to_world * nalgebra::point![0.0, 0.0, -2.0];
        let balls = [
            Ball {
                id: 1,
                position: center.coords.cast::<f64>().into(),
                velocity: [0.0; 3],
            },
            Ball {
                id: 2,
                position: behind.coords.cast::<f64>().into(),
                velocity: [0.0; 3],
            },
        ];
        let objects = detect(&mut data, &sample, &balls, &FieldDimensions::SPL_2025);
        let balls: Vec<_> = objects.iter().filter(|o| o.label == Label::Ball).collect();
        assert_eq!(balls.len(), 1);
        let area = balls[0].bounding_box.area;
        assert!(((area.min.x() + area.max.x()) / 2.0 - 320.0).abs() < 0.001);
        assert!(((area.min.y() + area.max.y()) / 2.0 - 272.0).abs() < 0.001);
    }

    #[test]
    fn landmark_budget_preserves_objects_posts_and_the_widest_marks() {
        let object = |label, width| Object {
            label,
            bounding_box: BoundingBox {
                area: Rectangle {
                    min: point![0.0, 0.0],
                    max: point![width, 5.0],
                },
                confidence: 1.0,
            },
        };
        let mut detections: Vec<_> = (1..=10)
            .map(|width| object(Label::TSpot, width as f32))
            .collect();
        for label in [Label::Ball, Label::Robot, Label::GoalPost] {
            detections.push(object(label, 0.5));
        }
        select_landmarks(&mut detections);
        assert_eq!(detections.len(), 10);
        for label in [Label::Ball, Label::Robot, Label::GoalPost] {
            assert!(detections.iter().any(|o| o.label == label));
        }
        assert!(
            detections
                .iter()
                .filter(|o| o.label == Label::TSpot)
                .all(|o| o.bounding_box.area.max.x() >= 4.0)
        );
    }

    #[test]
    fn observation_noise_is_repeatable_and_never_changes_truth() {
        let truth = vec![Object {
            label: Label::Robot,
            bounding_box: BoundingBox {
                area: Rectangle {
                    min: point![100.0, 100.0],
                    max: point![120.0, 150.0],
                },
                confidence: 1.0,
            },
        }];
        let mut a = ObservationNoise::default();
        let mut b = ObservationNoise::default();
        let config = ObservationParameters {
            pixel_noise_std_dev: 2.0,
            seed: 42,
            ..Default::default()
        };
        for _ in 0..20 {
            let aa = a.apply(&truth, &config);
            let bb = b.apply(&truth, &config);
            assert_eq!(aa[0].bounding_box.area, bb[0].bounding_box.area);
            assert!(
                ((aa[0].bounding_box.area.max - aa[0].bounding_box.area.min)
                    - linear_algebra::vector![20.0, 50.0])
                .norm()
                    < 1e-4
            );
        }
        assert_eq!(truth[0].bounding_box.area.min, point![100.0, 100.0]);
        let lost = ObservationParameters {
            detection_dropout_probability: 1.0,
            ..Default::default()
        };
        assert!(a.apply(&truth, &lost).is_empty());
        assert_eq!(
            a.apply(&truth, &ObservationParameters::default())[0]
                .bounding_box
                .area,
            truth[0].bounding_box.area
        );
        assert!(
            ObservationParameters {
                pixel_noise_std_dev: f32::NAN,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            ObservationParameters {
                detection_dropout_probability: -0.1,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn scene_geometry_occludes_balls_and_posts_keep_ground_anchors() {
        use mujoco_rs::prelude::{MjData, MjSpec, MjtGeomBase};
        let mut data = model();
        let binding = RobotBinding::new(&data, "").unwrap();
        let sample = binding.observe(&data);
        let field = FieldDimensions::SPL_2025;
        let objects = detect(&mut data, &sample, &[], &field);
        for post in objects.iter().filter(|o| o.label == Label::GoalPost) {
            let anchor = point![
                (post.bounding_box.area.min.x() + post.bounding_box.area.max.x()) / 2.0,
                post.bounding_box.area.max.y()
            ];
            assert!([Side::Left, Side::Right].iter().any(|&side| {
                let position = field.goal_post(Half::Opponent, side);
                let camera = sample.camera_to_world.inverse()
                    * nalgebra::point![position.x(), position.y(), 0.0];
                (anchor
                    - sample
                        .head_to_pixel
                        .intrinsic
                        .project(linear_algebra::Vector3::wrap(camera.coords))
                        .unwrap())
                .norm()
                    < 0.001
            }));
        }
        assert_eq!(
            objects
                .iter()
                .filter(|o| o.label == Label::GoalPost)
                .count(),
            2
        );
        let occluder = sample.camera_to_world * nalgebra::point![0.0, 0.0, 1.0];
        let target = sample.camera_to_world * nalgebra::point![0.0, 0.0, 2.0];
        let mut spec =
            MjSpec::from_xml(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/k1_robot.xml")).unwrap();
        spec.world_body_mut()
            .add_geom()
            .with_type(MjtGeomBase::mjGEOM_BOX)
            .with_size([0.1; 3])
            .with_pos(occluder.coords.cast::<f64>().into());
        let mut data = MjData::new(std::sync::Arc::new(spec.compile().unwrap()));
        data.forward();
        let sample = RobotBinding::new(&data, "").unwrap().observe(&data);
        let ball = Ball {
            id: 1,
            position: target.coords.cast::<f64>().into(),
            velocity: [0.0; 3],
        };
        assert!(
            !detect(&mut data, &sample, &[ball], &field)
                .iter()
                .any(|o| o.label == Label::Ball)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn real_obstacle_filter_consumes_robot_boxes_and_expires_them() {
        use coordinate_systems::{Ground, Robot};
        use ros_z_streams::CreateAnnouncingPublisher;
        use std::{sync::Arc, time::Duration};
        use types::obstacles::{Obstacle, ObstacleKind};
        let context = Arc::new(
            ContextBuilder::isolated_for_test()
                .with_parameter_layers([std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../etc/parameters/base")])
                .build()
                .await
                .unwrap(),
        );
        let node = context
            .create_node("obstacle_fixture")
            .build()
            .await
            .unwrap();
        let field = node
            .publisher::<FieldDimensions>("field_dimensions")
            .build()
            .await
            .unwrap();
        let camera = node
            .publisher::<HeadCamera>("head_to_left_camera_pixel")
            .qos(retained_qos())
            .build()
            .await
            .unwrap();
        let ground = node
            .publisher::<Option<linear_algebra::Isometry3<Robot, Ground>>>("robot_to_ground")
            .build()
            .await
            .unwrap();
        let kinematics = node
            .publisher::<kinematics::robot_kinematics::RobotKinematics>("robot_kinematics")
            .build()
            .await
            .unwrap();
        let detections = node
            .announcing_publisher::<Vec<Object<Label>>>("detected_objects")
            .await
            .unwrap();
        let odometry = node
            .announcing_publisher::<linear_algebra::Pose2<coordinate_systems::Odometry>>(
                "inputs/odometry",
            )
            .await
            .unwrap();
        let obstacles = node
            .subscriber::<Vec<Obstacle>>("obstacles")
            .cache(1)
            .build()
            .await
            .unwrap();
        let task = tokio::spawn(obstacle_filter::run_boxed(context.clone()));
        let sample = {
            let data = model();
            RobotBinding::new(&data, "").unwrap().observe(&data)
        };
        let position = point![2.0, 0.3];
        let ground_camera = sample.head_to_pixel
            * sample.kinematics.head.head_to_robot.inverse()
            * sample.ground_to_robot;
        let pixel = ground_camera.ground_to_pixel(position).unwrap();
        camera
            .publish(node.clock().now(), &sample.head_to_pixel)
            .await
            .unwrap();
        let object = Object {
            label: Label::Robot,
            bounding_box: BoundingBox {
                area: Rectangle {
                    min: point![pixel.x() - 20.0, pixel.y() - 80.0],
                    max: point![pixel.x() + 20.0, pixel.y()],
                },
                confidence: 1.0,
            },
        };
        for _ in 0..80 {
            let time = node.clock().now();
            field
                .publish(time, &FieldDimensions::SPL_2025)
                .await
                .unwrap();
            kinematics.publish(time, &sample.kinematics).await.unwrap();
            ground
                .publish(time, &Some(sample.ground_to_robot.inverse()))
                .await
                .unwrap();
            odometry
                .announce(time)
                .await
                .unwrap()
                .publish(&linear_algebra::Pose2::new(point![0.0, 0.0], 0.0))
                .await
                .unwrap();
            detections
                .announce(time)
                .await
                .unwrap()
                .publish(&vec![object])
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let output = obstacles.get_latest().expect("no obstacle frames");
        let robot = output
            .iter()
            .find(|o| o.kind == ObstacleKind::Robot)
            .expect("robot fixture not acquired");
        assert!((robot.position - position).norm() < 0.001);
        for _ in 0..45 {
            let time = node.clock().now();
            odometry
                .announce(time)
                .await
                .unwrap()
                .publish(&linear_algebra::Pose2::new(point![0.0, 0.0], 0.0))
                .await
                .unwrap();
            detections
                .announce(time)
                .await
                .unwrap()
                .publish(&vec![])
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(
            !obstacles
                .get_latest()
                .unwrap()
                .iter()
                .any(|o| o.kind == ObstacleKind::Robot)
        );
        task.abort();
        let _ = task.await;
        context.shutdown().unwrap();
    }

    #[test]
    fn camera_motion_composes_and_does_not_cross_reset_epochs() {
        let mut motion = CameraMotion::default();
        let first = Isometry3::new(
            nalgebra::vector![2.0, 3.0, 1.0],
            nalgebra::vector![0.1, 0.2, 0.3],
        );
        let second = first
            * Isometry3::new(
                nalgebra::vector![0.2, 0.0, 0.01],
                nalgebra::vector![0.0, 0.1, 0.2],
            );
        let third = second
            * Isometry3::new(
                nalgebra::vector![0.3, 0.0, 0.0],
                nalgebra::vector![0.0, -0.1, 0.0],
            );
        let initial = motion.observe(0, Time::from_nanos(1), first);
        assert!(initial.delta.is_none());
        assert!(
            initial
                .current_left_camera_to_visual_odometer
                .translation
                .vector
                .norm()
                < 1e-6
        );
        let a = motion.observe(0, Time::from_nanos(2), second);
        let total = motion.observe(0, Time::from_nanos(3), third);
        let b = total.delta.unwrap();
        assert_eq!(b.previous_time, Time::from_nanos(2));
        assert_eq!(total.time, Time::from_nanos(3));
        let composed = a.delta.unwrap().current_left_camera_to_previous_left_camera
            * b.current_left_camera_to_previous_left_camera;
        assert!(
            (composed.translation.vector
                - total
                    .current_left_camera_to_visual_odometer
                    .translation
                    .vector)
                .norm()
                < 1e-5
        );
        assert!(
            composed
                .rotation
                .angle_to(&total.current_left_camera_to_visual_odometer.rotation)
                < 1e-5
        );
        let reset = motion.observe(1, Time::from_nanos(4), first);
        assert!(reset.delta.is_none());
    }
}

#[cfg(test)]
mod tracking_output_gate_tests {
    use super::*;
    use coordinate_systems::{Field, Robot};
    use coordinate_systems::{Ground, Head, LeftCamera};
    use field_mark_association::{
        AssociationInput, FieldMarkAssociationParameters, GlobalAssociationInput,
        associate_global_visual_features, associate_visual_features, find_detected_visual_features,
    };
    use linear_algebra::Isometry3;
    use projection::{CameraMatrix, Pinhole};

    // Keep the original recorded fixtures independent of the current wire format.
    #[derive(Deserialize)]
    struct StartupCamera {
        ground_to_robot: Isometry3<Ground, Robot>,
        robot_to_head: Isometry3<Robot, Head>,
        head_to_camera: Isometry3<Head, LeftCamera>,
        intrinsics: Pinhole,
    }

    #[derive(Deserialize)]
    struct TrackingCamera {
        robot_to_camera: Isometry3<Robot, LeftCamera>,
        intrinsics: Pinhole,
    }

    #[derive(Deserialize)]
    struct Startup {
        camera: StartupCamera,
        objects: Vec<Object<Label>>,
        field: FieldDimensions,
    }

    fn check_startup(params: &FieldMarkAssociationParameters) {
        let mut start: Startup =
            serde_json::from_str(include_str!("../tests/fixtures/localization_startup.json"))
                .unwrap();
        select_landmarks(&mut start.objects);
        let features = find_detected_visual_features(&start.objects);
        let result = associate_global_visual_features(GlobalAssociationInput {
            visual_features: &features,
            robot_to_ground: start.camera.ground_to_robot.inverse().rotation(),
            robot_to_camera_pixel: &CameraMatrix::new(
                start.camera.head_to_camera * start.camera.robot_to_head,
                start.camera.intrinsics,
            ),
            field_dimensions: &start.field,
            parameters: &params.global_localizer,
            heading: None,
        })
        .expect("visible startup landmarks did not match");
        assert!(result.associations.len() >= 3);
    }

    #[test]
    fn localization_startup_frame_acquires_with_production_parameters() {
        let params = json5::from_str(include_str!(
            "../../../etc/parameters/base/field_mark_association.json5"
        ))
        .unwrap();
        check_startup(&params);
    }

    #[derive(Deserialize)]
    struct Fixture {
        pose_hint: Isometry3<Robot, Field>,
        camera: TrackingCamera,
        objects: Vec<Object<Label>>,
        field_dimensions: FieldDimensions,
        truth_robot_to_field: Isometry3<Robot, Field, f64>,
        truth_robot_to_camera: Isometry3<Robot, coordinate_systems::Camera>,
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sparse_tracking_matches_the_recorded_landmarks_in_both_views() {
        let fixtures: Vec<Fixture> =
            serde_json::from_str(include_str!("../tests/fixtures/tracking_output_gate.json"))
                .unwrap();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let context = ContextBuilder::isolated_for_test()
            .with_namespace("/synthetic_tracking_gate")
            .with_parameter_layers([
                root.join("../../etc/parameters/base"),
                root.join("parameters"),
            ])
            .build()
            .await
            .unwrap();
        let node = context.create_node("gate_test").build().await.unwrap();
        let configured = node
            .bind_parameter_as::<FieldMarkAssociationParameters>("field_mark_association")
            .unwrap();
        let params = configured.snapshot();
        check_startup(params.typed());
        for fixture in &fixtures {
            let features = find_detected_visual_features(&fixture.objects);
            use types::localization::{LocalizationState, LocalizationStatus, PoseEstimate};
            let time = Time::from_nanos(1);
            let result = associate_visual_features(
                AssociationInput {
                    status: &LocalizationStatus {
                        time,
                        epoch: 0,
                        generation: 1,
                        state: LocalizationState::Tracking,
                        heading: None,
                    },
                    attitude: None,
                    tracking: Some(&PoseEstimate {
                        pose: Isometry3::wrap(fixture.pose_hint.inner.cast::<f64>()),
                        // The recorded predictor has up to 0.044 rad of yaw error.
                        covariance: nalgebra::SMatrix::identity() * 0.02_f64.powi(2),
                    }),
                    visual_features: &features,
                    robot_to_camera_pixel: &CameraMatrix::new(
                        fixture.camera.robot_to_camera,
                        fixture.camera.intrinsics,
                    ),
                    field_dimensions: &fixture.field_dimensions,
                    time,
                },
                params.typed(),
            )
            .expect("tracking rejected a recorded sparse pair");
            assert_eq!(result.associations.len(), 2, "lost a correct sparse pair");
            for association in result.associations {
                let robot = fixture.truth_robot_to_field.inverse().inner
                    * association.field_point.inner.cast::<f64>();
                let camera = fixture.truth_robot_to_camera.inner * robot.cast::<f32>();
                let pixel = fixture
                    .camera
                    .intrinsics
                    .project(linear_algebra::Vector3::wrap(camera.coords))
                    .unwrap();
                assert!((pixel - association.detection).norm() < 0.01);
            }
        }
        context.shutdown().unwrap();
    }
}
