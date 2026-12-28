use std::{boxed::Box, future::Future, pin::Pin};
use std::{sync::Arc, time::Duration};

use camera_lookup::ground_camera_at;
use color_eyre::Result;
use filtering::{
    kalman_filter::KalmanFilter, multivariate_normal_distribution::MultivariateNormalDistribution,
};
use geometry::rectangle::Rectangle;
use hsl_network_messages::PlayerNumber;
use itertools::{chain, iproduct};
use kinematics::robot_kinematics::RobotKinematics;
use na::Matrix2;
use nalgebra as na;
use serde::{Deserialize, Serialize};

use coordinate_systems::{Field, Ground, Head, LeftCameraPixel as Pixel, Robot};
use linear_algebra::{IntoFramed, Isometry2, Isometry3, Point2, point};
use projection::CameraMatrix;
use ros_z::{prelude::*, qos::QosDurability, time::Time};
use ros_z_streams::CreateFutureMapBuilder;
use tokio::task::block_in_place;
use types::fall_detection::{FallDetection, Posture};
use types::{
    field_dimensions::FieldDimensions,
    localization::{
        LocalizationEstimate, MAX_GROUND_POSE_TIME_DISTANCE, project_ground_to_field,
        robot_to_ground_at,
    },
    object_detection::{Object, RobocupObjectLabel},
    obstacle_filter::Hypothesis,
    obstacles::{Obstacle, ObstacleKind},
    parameters::ObstacleFilterParameters,
    players::Players,
    primary_state::PrimaryState,
    time_wrapper::TimeWrapper,
    world_state::PlayerState,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ObstacleFilter {
    hypotheses: Vec<Hypothesis>,
    last_primary_state: PrimaryState,
}

impl Default for ObstacleFilter {
    fn default() -> Self {
        Self {
            hypotheses: Vec::new(),
            last_primary_state: PrimaryState::Damping,
        }
    }
}

#[derive(PartialEq)]
enum MeasurementKind {
    Own,
    NetworkRobot,
}

pub fn run_boxed(ctx: Arc<Context>) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
    Box::pin(run(ctx))
}

async fn run(ctx: Arc<Context>) -> Result<()> {
    let node = ctx.create_node("obstacle_filter").build().await?;

    let parameters = node.bind_parameter_as::<ObstacleFilterParameters>("obstacle_filter")?;
    let field_dimensions_cache = node
        .subscriber::<FieldDimensions>("field_dimensions")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .cache(1)
        .build()
        .await?;
    let head = node
        .subscriber::<CameraMatrix<Head, Pixel>>("head_to_left_camera_pixel")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .cache(10)
        .build()
        .await?;
    let kinematics = node
        .subscriber::<RobotKinematics>("robot_kinematics")
        .cache(10)
        .build()
        .await?;
    let player_number_cache = node
        .subscriber::<PlayerNumber>("player_number")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .cache(1)
        .build()
        .await?;
    let player_states_subscriber = node
        .subscriber::<Players<Option<TimeWrapper<PlayerState>>>>("player_states")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;
    let current_odometry_to_last_odometry_cache = node
        .subscriber::<na::Isometry2<f32>>("current_odometry_to_last_odometry")
        .cache(10)
        .build()
        .await?;
    let primary_state_cache = node
        .subscriber::<PrimaryState>("primary_state")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .cache(1)
        .build()
        .await?;
    let localization = node
        .subscriber::<LocalizationEstimate>("localization/estimate")
        .cache(128)
        .with_stamp(|estimate| estimate.time)
        .build()
        .await?;
    let ground = node
        .subscriber::<Option<Isometry3<Robot, Ground>>>("robot_to_ground")
        .cache(128)
        .build()
        .await?;
    let ground_to_field_at = |time: Time| {
        let estimate = localization.get_nearest(time)?;
        if estimate.time.abs_diff(time) > MAX_GROUND_POSE_TIME_DISTANCE {
            return None;
        }
        Some(project_ground_to_field(
            estimate.robot_to_field?.pose,
            robot_to_ground_at(&ground, estimate.time)?,
        ))
    };
    let fall_detection_cache = node
        .subscriber::<FallDetection>("fall_detection/status")
        .cache(10)
        .build()
        .await?;

    let mut detections = node
        .create_future_map_builder()
        .create_future_subscriber::<Vec<Object<RobocupObjectLabel>>>(
            "detected_objects",
            Duration::from_millis(50),
        )
        .await?
        .build();

    let obstacle_filter_hypotheses_pub = node
        .publisher::<Vec<Hypothesis>>("obstacle_filter_hypotheses")
        .build()
        .await?;
    let obstacles_pub = node.publisher::<Vec<Obstacle>>("obstacles").build().await?;

    let mut obstacle_filter = ObstacleFilter::default();
    let mut last_processed_player_state_times = Players::new(None);
    loop {
        let obstacles = tokio::select! {
            received_detections = detections.recv() => {
                let parameters_snapshot = parameters.snapshot();
                let parameters = parameters_snapshot.typed();
                let item = received_detections?;
                block_in_place(|| {
                    let field_dimensions = field_dimensions_cache.get_latest()?;
                    if item.persistent.is_empty() {
                        return None;
                    }
                    let mut last_ground_to_field = None;
                    for (detection_time, (detected_objects,)) in item.persistent {
                        let detected_objects = detected_objects.unwrap_or_default();
                        let camera_matrix = ground_camera_at(&head, &kinematics, &ground, detection_time)
                            .filter(|(stamp, _)| {
                                stamp.abs_diff(detection_time) <= MAX_GROUND_POSE_TIME_DISTANCE
                            });
                        let current_odometry_to_last_odometry =
                            current_odometry_to_last_odometry_cache.get_nearest(detection_time);
                        last_ground_to_field = ground_to_field_at(detection_time);

                        obstacle_filter.process_detection(
                            detection_time,
                            parameters,
                            &detected_objects,
                            camera_matrix.as_ref().map(|(_, matrix)| matrix),
                            current_odometry_to_last_odometry.as_ref().map(Arc::as_ref),
                        );

                        let primary_state = primary_state_cache
                            .get_latest()
                            .map(|primary_state| *primary_state)
                            .unwrap_or(PrimaryState::Damping);
                        let fall_detection = fall_detection_cache.get_latest();

                        obstacle_filter.maintain_hypotheses(
                            node.clock().now(),
                            parameters,
                            primary_state,
                            fall_detection.as_ref().map(Arc::as_ref),
                        );
                    }
                    Some(obstacle_filter.obstacles(
                        parameters,
                        field_dimensions.as_ref(),
                        last_ground_to_field.as_ref(),
                    ))
                })
            }
            received_player_states = player_states_subscriber.recv() => {
                let parameters_snapshot = parameters.snapshot();
                let parameters = parameters_snapshot.typed();
                let player_states = received_player_states?;
                block_in_place(|| {
                    let own_player_number = player_number_cache
                        .get_latest()
                        .map(|player_number| *player_number);
                    let network_player_states = take_new_network_player_states(
                        &player_states,
                        own_player_number,
                        &mut last_processed_player_state_times,
                    );
                    let mut last_ground_to_field = None;

                    for (player_state_time, player_state) in network_player_states {
                        let Some(ground_to_field) =
                            ground_to_field_at(player_state_time)
                        else {
                            continue;
                        };

                        obstacle_filter.process_network_player_state(
                            player_state_time,
                            parameters,
                            &player_state,
                            &ground_to_field,
                        );
                        last_ground_to_field = Some(ground_to_field);
                    }

                    let ground_to_field = last_ground_to_field?;
                    let field_dimensions = field_dimensions_cache.get_latest()?;
                    let primary_state = primary_state_cache
                        .get_latest()
                        .map(|primary_state| *primary_state)
                        .unwrap_or(PrimaryState::Damping);
                    let fall_detection = fall_detection_cache.get_latest();

                    obstacle_filter.maintain_hypotheses(
                        node.clock().now(),
                        parameters,
                        primary_state,
                        fall_detection.as_ref().map(Arc::as_ref),
                    );

                    Some(obstacle_filter.obstacles(
                        parameters,
                        field_dimensions.as_ref(),
                        Some(&ground_to_field),
                    ))
                })
            }
        };

        if let Some(obstacles) = obstacles {
            obstacle_filter_hypotheses_pub
                .publish_if_subscribed(node.clock().now(), || async { &obstacle_filter.hypotheses })
                .await?;
            obstacles_pub
                .publish(node.clock().now(), &obstacles)
                .await?;
        }
    }
}

impl ObstacleFilter {
    fn process_detection(
        &mut self,
        detection_time: Time,
        parameters: &ObstacleFilterParameters,
        detected_objects: &[Object<RobocupObjectLabel>],
        camera_matrix: Option<&CameraMatrix<Ground, Pixel>>,
        current_odometry_to_last_odometry: Option<&na::Isometry2<f32>>,
    ) {
        let current_odometry_to_last_odometry = current_odometry_to_last_odometry
            .copied()
            .unwrap_or_default();
        self.predict_hypotheses_with_odometry(
            current_odometry_to_last_odometry.inverse(),
            Matrix2::from_diagonal(&parameters.process_noise),
        );

        if let Some(camera_matrix) = camera_matrix
            && parameters.use_detected_objects
        {
            let measured_object_positions =
                measured_object_positions(parameters, detected_objects, camera_matrix);

            for (kind, position, measurement_noise) in measured_object_positions {
                self.update_hypotheses_with_measurement(
                    position,
                    kind,
                    detection_time,
                    parameters.object_detection_measurement_matching_distance,
                    Matrix2::from_diagonal(&measurement_noise),
                    MeasurementKind::Own,
                );
            }
        }
    }

    fn process_network_player_state(
        &mut self,
        player_state_time: Time,
        parameters: &ObstacleFilterParameters,
        player_state: &PlayerState,
        ground_to_field: &Isometry2<Ground, Field>,
    ) {
        let player_position = measured_player_position(player_state, ground_to_field);
        self.update_hypotheses_with_measurement(
            player_position,
            ObstacleKind::Robot,
            player_state_time,
            parameters.network_robot_measurement_matching_distance,
            Matrix2::from_diagonal(&parameters.network_robot_measurement_noise),
            MeasurementKind::NetworkRobot,
        );
    }

    fn maintain_hypotheses(
        &mut self,
        now: Time,
        parameters: &ObstacleFilterParameters,
        primary_state: PrimaryState,
        fall_detection: Option<&FallDetection>,
    ) {
        self.hypotheses.retain(|hypothesis| {
            now.duration_since(hypothesis.last_update) < parameters.hypothesis_timeout
        });
        self.merge_hypotheses(parameters.hypothesis_merge_distance);

        let became_unpenalized = self.last_primary_state == PrimaryState::Penalized
            && primary_state != PrimaryState::Penalized;

        let is_upright = fall_detection.is_some_and(|fall_detection| {
            fall_detection.is_valid(now) && fall_detection.posture == Posture::Upright
        });

        self.last_primary_state = primary_state;

        if became_unpenalized {
            self.hypotheses.clear();
        }
        if !is_upright {
            self.hypotheses
                .retain(|obstacle| obstacle.obstacle_kind != ObstacleKind::Unknown);
        }
    }

    fn obstacles(
        &self,
        parameters: &ObstacleFilterParameters,
        field_dimensions: &FieldDimensions,
        ground_to_field: Option<&Isometry2<Ground, Field>>,
    ) -> Vec<Obstacle> {
        let obstacles = self
            .hypotheses
            .iter()
            .filter(|hypothesis| {
                hypothesis.measurement_count > parameters.measurement_count_threshold
            })
            .map(|hypothesis| {
                let (radius_at_hip_height, radius_at_foot_height) = match hypothesis.obstacle_kind {
                    ObstacleKind::Robot => (
                        parameters.robot_obstacle_radius_at_hip_height,
                        parameters.robot_obstacle_radius_at_foot_height,
                    ),
                    ObstacleKind::Person => (
                        parameters.person_obstacle_radius,
                        parameters.person_obstacle_radius,
                    ),
                    ObstacleKind::GoalPost => (
                        parameters.goal_post_obstacle_radius,
                        parameters.goal_post_obstacle_radius,
                    ),
                    ObstacleKind::Unknown => (
                        parameters.unknown_obstacle_radius,
                        parameters.unknown_obstacle_radius,
                    ),
                    _ => panic!("Unexpected obstacle radius"),
                };
                Obstacle {
                    position: hypothesis.state.mean.framed().as_point(),
                    kind: hypothesis.obstacle_kind,
                    radius_at_hip_height,
                    radius_at_foot_height,
                }
            });
        let goal_posts = calculate_goal_post_positions(ground_to_field, field_dimensions);
        let goal_post_obstacles = goal_posts
            .into_iter()
            .map(|goal_post| Obstacle::goal_post(goal_post, parameters.goal_post_obstacle_radius));

        chain!(obstacles, goal_post_obstacles).collect()
    }

    fn predict_hypotheses_with_odometry(
        &mut self,
        last_odometry_to_current_odometry: na::Isometry2<f32>,
        process_noise: Matrix2<f32>,
    ) {
        for hypothesis in &mut self.hypotheses {
            let state_prediction = last_odometry_to_current_odometry
                .rotation
                .to_rotation_matrix();
            let control_input_model = Matrix2::identity();
            let odometry_translation = last_odometry_to_current_odometry.translation.vector;
            hypothesis.state.predict(
                *state_prediction.matrix(),
                control_input_model,
                odometry_translation,
                process_noise,
            )
        }
    }

    fn update_hypotheses_with_measurement(
        &mut self,
        detected_position: Point2<Ground>,
        detected_obstacle_kind: ObstacleKind,
        detection_time: Time,
        matching_distance: f32,
        measurement_noise: Matrix2<f32>,
        kind: MeasurementKind,
    ) {
        let mut matching_hypotheses = self
            .hypotheses
            .iter_mut()
            .filter(|hypothesis| {
                (hypothesis.state.mean - detected_position.inner.coords).norm() < matching_distance
            })
            .peekable();
        if matching_hypotheses.peek().is_none() {
            self.spawn_hypothesis(
                detected_position,
                detected_obstacle_kind,
                detection_time,
                measurement_noise,
            );
            return;
        }
        let measurement_noise = if kind == MeasurementKind::NetworkRobot {
            measurement_noise
        } else {
            measurement_noise * (detected_position.coords().norm_squared() + f32::EPSILON)
        };
        for hypothesis in matching_hypotheses {
            hypothesis.state.update(
                Matrix2::identity(),
                detected_position.inner.coords,
                measurement_noise,
            );
            hypothesis.obstacle_kind =
                refine_obstacle_kind(hypothesis.obstacle_kind, detected_obstacle_kind);
            hypothesis.measurement_count += 1;
            hypothesis.last_update = detection_time;
        }
    }

    fn spawn_hypothesis(
        &mut self,
        detected_position: Point2<Ground>,
        obstacle_kind: ObstacleKind,
        detection_time: Time,
        initial_covariance: Matrix2<f32>,
    ) {
        let new_hypothesis = Hypothesis {
            state: MultivariateNormalDistribution {
                mean: detected_position.inner.coords,
                covariance: initial_covariance,
            },
            obstacle_kind,
            measurement_count: 1,
            last_update: detection_time,
        };
        self.hypotheses.push(new_hypothesis);
    }

    fn merge_hypotheses(&mut self, merge_distance: f32) {
        let mut deduplicated_hypotheses = Vec::<Hypothesis>::new();
        for hypothesis in self.hypotheses.drain(..) {
            let hypothesis_in_merge_distance =
                deduplicated_hypotheses
                    .iter_mut()
                    .find(|existing_hypothesis| {
                        (existing_hypothesis.state.mean - hypothesis.state.mean).norm()
                            < merge_distance
                    });
            if let Some(existing_hypothesis) = hypothesis_in_merge_distance {
                existing_hypothesis.state.update(
                    Matrix2::identity(),
                    hypothesis.state.mean,
                    hypothesis.state.covariance,
                );
                existing_hypothesis.obstacle_kind = refine_obstacle_kind(
                    existing_hypothesis.obstacle_kind,
                    hypothesis.obstacle_kind,
                );
            } else {
                deduplicated_hypotheses.push(hypothesis);
            }
        }
        self.hypotheses = deduplicated_hypotheses;
    }
}

fn refine_obstacle_kind(existing: ObstacleKind, incoming: ObstacleKind) -> ObstacleKind {
    match existing {
        ObstacleKind::Robot | ObstacleKind::GoalPost | ObstacleKind::Person => existing,
        ObstacleKind::Unknown => incoming,
        _ => panic!("Unexpected obstacle kind"),
    }
}

fn measured_object_positions(
    parameters: &ObstacleFilterParameters,
    detected_objects: &[Object<RobocupObjectLabel>],
    camera_matrix: &CameraMatrix<Ground, Pixel>,
) -> impl Iterator<Item = (ObstacleKind, Point2<Ground>, na::Vector2<f32>)> {
    detected_objects.iter().filter_map(|detected_object| {
        let Object {
            label,
            bounding_box,
        } = detected_object;

        let (kind, measurement_noise, confidence_threshold) = match label {
            RobocupObjectLabel::GoalPost => (
                ObstacleKind::GoalPost,
                parameters.goal_post_measurement_noise,
                parameters.goal_post_confidence_threshold,
            ),
            RobocupObjectLabel::Robot => (
                ObstacleKind::Robot,
                parameters.robot_measurement_noise,
                parameters.robot_confidence_threshold,
            ),
            _ => return None,
        };

        if bounding_box.confidence < confidence_threshold {
            return None;
        }

        let bottom_center_position = {
            let Rectangle { min, max } = bounding_box.area;

            point![min.x() + (max.x() - min.x()) / 2.0, max.y()]
        };

        let obstacle_center: Point2<Ground> =
            camera_matrix.pixel_to_ground(bottom_center_position).ok()?;

        Some((kind, obstacle_center, measurement_noise))
    })
}

fn take_new_network_player_states(
    players: &Players<Option<TimeWrapper<PlayerState>>>,
    own_player_number: Option<PlayerNumber>,
    last_processed_player_state_times: &mut Players<Option<Time>>,
) -> Vec<(Time, PlayerState)> {
    let Some(own_player_number) = own_player_number else {
        return Vec::new();
    };

    let mut updates = Vec::new();
    for (player_number, player_state) in players.iter() {
        let Some(player_state) = player_state else {
            continue;
        };
        if last_processed_player_state_times[player_number]
            .is_some_and(|last_processed| player_state.time <= last_processed)
        {
            continue;
        }
        last_processed_player_state_times[player_number] = Some(player_state.time);

        if player_number != own_player_number {
            updates.push((player_state.time, player_state.inner));
        }
    }
    updates
}

fn measured_player_position(
    player_state: &PlayerState,
    ground_to_field: &Isometry2<Ground, Field>,
) -> Point2<Ground> {
    let field_to_ground = ground_to_field.inverse();
    field_to_ground * player_state.pose.position()
}

fn calculate_goal_post_positions(
    ground_to_field: Option<&Isometry2<Ground, Field>>,
    field_dimensions: &FieldDimensions,
) -> Vec<Point2<Ground>> {
    ground_to_field
        .map(|ground_to_field| {
            let field_to_robot = ground_to_field.inverse();
            iproduct!([-1.0, 1.0], [-1.0, 1.0]).map(move |(x_sign, y_sign)| {
                let radius = field_dimensions.goal_post_diameter / 2.0;
                let position_on_field = point![
                    x_sign
                        * (field_dimensions.length / 2.0
                            + field_dimensions.goal_post_diameter / 2.0
                            - field_dimensions.line_width / 2.0),
                    y_sign * (field_dimensions.goal_inner_width / 2.0 + radius)
                ];
                field_to_robot * position_on_field
            })
        })
        .into_iter()
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use types::obstacles::ObstacleKind;

    #[test]
    fn obstacle_filter_starts_without_hypotheses() {
        let filter = ObstacleFilter::default();
        assert!(filter.hypotheses.is_empty());
        assert_eq!(filter.last_primary_state, PrimaryState::Damping);
    }

    #[test]
    fn measurements_spawn_then_update_every_matching_hypothesis() {
        let mut filter = ObstacleFilter::default();
        let detection_time = ros_z::time::Time::from_nanos(1);
        let position = linear_algebra::point![1.0, 2.0];

        filter.update_hypotheses_with_measurement(
            position,
            ObstacleKind::Robot,
            detection_time,
            0.5,
            nalgebra::Matrix2::identity(),
            MeasurementKind::Own,
        );

        assert_eq!(filter.hypotheses.len(), 1);
        assert_eq!(filter.hypotheses[0].obstacle_kind, ObstacleKind::Robot);
        assert_eq!(filter.hypotheses[0].measurement_count, 1);
        assert_eq!(filter.hypotheses[0].last_update, detection_time);

        filter.spawn_hypothesis(
            point!(1.1, 2.0),
            ObstacleKind::Unknown,
            detection_time,
            Matrix2::identity(),
        );
        let next_time = detection_time + Duration::from_millis(1);
        filter.update_hypotheses_with_measurement(
            position,
            ObstacleKind::GoalPost,
            next_time,
            0.5,
            Matrix2::identity(),
            MeasurementKind::Own,
        );
        assert_eq!(filter.hypotheses.len(), 2);
        for hypothesis in &filter.hypotheses {
            assert_eq!(hypothesis.measurement_count, 2);
            assert_eq!(hypothesis.last_update, next_time);
        }
        assert_eq!(filter.hypotheses[0].obstacle_kind, ObstacleKind::Robot);
        assert_eq!(filter.hypotheses[1].obstacle_kind, ObstacleKind::GoalPost);
    }

    #[test]
    fn maintenance_expires_and_merges_before_following_measurements() {
        let parameters = ObstacleFilterParameters {
            hypothesis_timeout: Duration::from_secs(1),
            hypothesis_merge_distance: 0.5,
            network_robot_measurement_matching_distance: 0.5,
            network_robot_measurement_noise: na::Vector2::repeat(1.0),
            ..Default::default()
        };
        let mut filter = ObstacleFilter::default();
        let now = Time::from_nanos(2_000_000_000);
        for (position, time) in [
            (point!(5.0, 0.0), Time::from_nanos(0)),
            (point!(1.0, 0.0), now),
            (point!(1.2, 0.0), now),
        ] {
            filter.spawn_hypothesis(position, ObstacleKind::Robot, time, Matrix2::identity());
        }
        filter.maintain_hypotheses(now, &parameters, PrimaryState::Damping, None);
        assert_eq!(filter.hypotheses.len(), 1);

        let player_state = PlayerState {
            pose: point!(1.1, 0.0).into(),
            head_yaw: 0.0,
            ball_position: None,
        };
        filter.process_network_player_state(
            now,
            &parameters,
            &player_state,
            &Isometry2::identity(),
        );
        filter.maintain_hypotheses(now, &parameters, PrimaryState::Damping, None);
        assert_eq!(filter.hypotheses.len(), 1);
        assert_eq!(filter.hypotheses[0].measurement_count, 2);
        let obstacles = filter.obstacles(&parameters, &FieldDimensions::SPL_2025, None);
        assert_eq!(obstacles.len(), 1);
        assert_eq!(
            obstacles[0].position.inner.coords,
            filter.hypotheses[0].state.mean
        );

        filter.last_primary_state = PrimaryState::Penalized;
        filter.maintain_hypotheses(now, &parameters, PrimaryState::Damping, None);
        assert!(filter.hypotheses.is_empty());
        filter.process_network_player_state(
            now,
            &parameters,
            &player_state,
            &Isometry2::identity(),
        );
        filter.maintain_hypotheses(now, &parameters, PrimaryState::Damping, None);
        assert_eq!(filter.hypotheses.len(), 1);
        assert_eq!(filter.hypotheses[0].measurement_count, 1);
    }

    #[test]
    fn measured_player_position_is_transformed_from_field_to_ground() {
        use linear_algebra::IntoTransform;
        use types::world_state::PlayerState;

        let ground_to_field: Isometry2<Ground, Field> =
            na::Isometry2::translation(1.0, 2.0).framed_transform();
        let player_state = PlayerState {
            pose: linear_algebra::point![3.0, 5.0].into(),
            head_yaw: 0.0,
            ball_position: None,
        };

        let position = measured_player_position(&player_state, &ground_to_field);

        assert_eq!(position, linear_algebra::point![2.0, 3.0]);
    }

    #[test]
    fn player_state_snapshots_extract_each_measurement_once() {
        use hsl_network_messages::PlayerNumber;

        let own_player_state = PlayerState {
            pose: linear_algebra::point![1.0, 2.0].into(),
            head_yaw: 0.0,
            ball_position: None,
        };
        let teammate_state = PlayerState {
            pose: linear_algebra::point![3.0, 4.0].into(),
            head_yaw: 0.0,
            ball_position: None,
        };
        let players = Players {
            two: Some(TimeWrapper {
                time: Time::from_nanos(2),
                inner: own_player_state,
            }),
            four: Some(TimeWrapper {
                time: Time::from_nanos(4),
                inner: teammate_state,
            }),
            ..Players::new(None)
        };
        let mut last_processed_player_state_times = Players::new(None);

        let entries = take_new_network_player_states(
            &players,
            Some(PlayerNumber::Two),
            &mut last_processed_player_state_times,
        );

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, Time::from_nanos(4));
        assert_eq!(entries[0].1.pose.position(), teammate_state.pose.position());
        assert_eq!(
            last_processed_player_state_times[PlayerNumber::Two],
            Some(Time::from_nanos(2))
        );
        assert_eq!(
            last_processed_player_state_times[PlayerNumber::Four],
            Some(Time::from_nanos(4))
        );

        let repeated_entries = take_new_network_player_states(
            &players,
            Some(PlayerNumber::Two),
            &mut last_processed_player_state_times,
        );
        assert!(repeated_entries.is_empty());

        let newer_teammate_state = PlayerState {
            pose: linear_algebra::point![5.0, 6.0].into(),
            head_yaw: 0.0,
            ball_position: None,
        };
        let updated_players = Players {
            four: Some(TimeWrapper {
                time: Time::from_nanos(6),
                inner: newer_teammate_state,
            }),
            ..players.clone()
        };

        let newer_entries = take_new_network_player_states(
            &updated_players,
            Some(PlayerNumber::Two),
            &mut last_processed_player_state_times,
        );

        assert_eq!(newer_entries.len(), 1);
        assert_eq!(newer_entries[0].0, Time::from_nanos(6));
        assert_eq!(
            newer_entries[0].1.pose.position(),
            newer_teammate_state.pose.position()
        );
    }
}
