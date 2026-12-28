use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use camera_lookup::ground_camera_at;
use color_eyre::{Result, eyre::WrapErr};
use filtering::multivariate_normal_distribution::MultivariateNormalDistribution;
use kinematics::robot_kinematics::RobotKinematics;
use linear_algebra::{Isometry2, Isometry3, Pose2, Vector2};
use linear_sum_assignment::{AssignmentSolver, Objective};
use nalgebra::{Matrix2, Matrix4};
use ndarray::Array2;
use ros_z::qos::QosDurability;

use coordinate_systems::{Ground, Head, LeftCameraPixel as Pixel, Odometry, Robot};
use geometry::circle::Circle;
use projection::CameraMatrix;
use ros_z::{context::Context, prelude::*, time::Time};
use ros_z_streams::CreateFutureMapBuilder;
use ros2::sensor_msgs::camera_info::CameraInfo;
use tokio::task::block_in_place;
use types::{
    ball_percept::BallPercept,
    ball_position::{BallPosition, HypotheticalBallPosition},
    field_dimensions::FieldDimensions,
    object_detection::{Object, RobocupObjectLabel},
    odometry,
    parameters::BallFilterParameters,
};

pub use crate::{
    filter::BallFilter,
    hypothesis::{BallHypothesis, BallMode},
};

mod filter;
mod hypothesis;

struct BallFilterOutput {
    ball_percepts: Vec<BallPercept>,
    best_hypothesis: Option<BallHypothesis>,
    filtered_ball: Option<BallPosition<Ground>>,
    hypothetical_ball_positions: Vec<HypotheticalBallPosition<Ground>>,
}

pub fn run_boxed(ctx: Arc<Context>) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
    Box::pin(run(ctx))
}

pub async fn run(ctx: Arc<Context>) -> Result<()> {
    let node = ctx.create_node("ball_filter").build().await?;

    let parameters = node.bind_parameter_as::<BallFilterParameters>("ball_filter")?;
    let field_dimensions_sub = node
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
        .cache(200)
        .build()
        .await?;
    let camera_info = node
        .subscriber::<CameraInfo>("inputs/camera_info")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .cache(10)
        .build()
        .await?;
    let kinematics = node
        .subscriber::<RobotKinematics>("robot_kinematics")
        .cache(200)
        .build()
        .await?;
    let ground = node
        .subscriber::<Option<Isometry3<Robot, Ground>>>("robot_to_ground")
        .cache(200)
        .build()
        .await?;
    let mut future_map = node
        .create_future_map_builder()
        .create_future_subscriber::<Pose2<Odometry>>("inputs/odometry", Duration::from_millis(1))
        .await?
        .create_future_subscriber::<Vec<Object<RobocupObjectLabel>>>(
            "detected_objects",
            Duration::from_millis(25),
        )
        .await?
        .build();
    let filter_state_pub = node
        .publisher::<BallFilter>("ball_filter/ball_filter_state")
        .build()
        .await?;
    let best_ball_hypothesis_pub = node
        .publisher::<Option<BallHypothesis>>("ball_filter/best_ball_hypothesis")
        .build()
        .await?;
    let filtered_balls_in_image_pub = node
        .publisher::<Vec<Circle<Pixel>>>("ball_filter/filtered_balls_in_image")
        .build()
        .await?;
    let ball_percepts_pub = node
        .publisher::<Vec<BallPercept>>("ball_filter/ball_percepts")
        .build()
        .await?;
    let ball_position_pub = node
        .publisher::<Option<BallPosition<Ground>>>("ball_filter/ball_position")
        .build()
        .await?;
    let hypothetical_ball_positions_pub = node
        .publisher::<Vec<HypotheticalBallPosition<Ground>>>(
            "ball_filter/hypothetical_ball_positions",
        )
        .build()
        .await?;

    let mut ball_filter = BallFilter::default();
    let mut assignment_solver = AssignmentSolver::default();
    let mut last_odometry = None;
    let mut last_prediction_time = None;

    loop {
        let parameters_snapshot = parameters.snapshot();
        let parameters = parameters_snapshot.typed();

        let future_map_item = future_map.recv().await?;

        let Some(field_dimensions) = field_dimensions_sub.get_latest() else {
            continue;
        };

        let (output, projection_camera) = block_in_place(|| -> Result<_> {
            let camera_at = |time| {
                let (stamp, matrix) = ground_camera_at(&head, &kinematics, &ground, time)?;
                if !camera_is_recent(time, stamp, parameters.maximum_camera_matrix_age) {
                    return None;
                }
                let info = camera_info.get_before(time)?;
                let size = linear_algebra::vector![info.width as f32, info.height as f32];
                Some((matrix, size))
            };
            let output_time = future_map_item
                .persistent
                .last_key_value()
                .map(|(time, _)| *time);
            let projection_time = output_time.or_else(|| {
                future_map_item
                    .temporary
                    .first_key_value()
                    .map(|(time, _)| *time)
            });
            let mut ball_percepts = Vec::new();

            for (time, (odometry_pose, detected_objects)) in future_map_item.persistent {
                if let Some(odometry_pose) = odometry_pose {
                    predict_hypotheses_from_odometry(
                        &mut ball_filter,
                        time,
                        odometry_pose,
                        &mut last_odometry,
                        &mut last_prediction_time,
                        parameters,
                    );
                }

                if let Some(detected_objects) = detected_objects {
                    let Some((camera_matrix, image_size)) = camera_at(time) else {
                        continue;
                    };
                    let projected_balls = project_detected_balls(
                        &detected_objects,
                        &camera_matrix,
                        parameters,
                        field_dimensions.ball_radius,
                    );

                    ball_percepts.extend_from_slice(&projected_balls);

                    advance_all_hypotheses(
                        &mut ball_filter,
                        &mut assignment_solver,
                        time,
                        &projected_balls,
                        (&camera_matrix, image_size),
                        parameters,
                        &field_dimensions,
                    )?;
                }
            }

            if let Some(output_time) = output_time {
                remove_invalid_and_merge_hypotheses(
                    &mut ball_filter,
                    output_time,
                    parameters,
                    &field_dimensions,
                );
            }

            let best_hypothesis = ball_filter
                .best_hypothesis(parameters.validity_output_threshold)
                .cloned();
            let filtered_ball = best_hypothesis
                .as_ref()
                .map(|hypothesis| hypothesis.position());

            let projection_camera = projection_time.and_then(camera_at);
            let hypothetical_ball_positions =
                hypothetical_ball_positions(&ball_filter, parameters.validity_output_threshold);

            Ok((
                BallFilterOutput {
                    ball_percepts,
                    best_hypothesis,
                    filtered_ball,
                    hypothetical_ball_positions,
                },
                projection_camera,
            ))
        })?;

        ball_percepts_pub
            .publish(node.clock().now(), &output.ball_percepts)
            .await?;
        filter_state_pub
            .publish_if_subscribed(node.clock().now(), || async { &ball_filter })
            .await?;
        best_ball_hypothesis_pub
            .publish_if_subscribed(node.clock().now(), || async { &output.best_hypothesis })
            .await?;
        filtered_balls_in_image_pub
            .publish_if_subscribed(node.clock().now(), || async {
                block_in_place(|| {
                    let Some((camera, image_size)) = projection_camera else {
                        return vec![];
                    };
                    let output_balls: Vec<_> = ball_filter
                        .hypotheses
                        .iter()
                        .filter(|hypothesis| {
                            hypothesis.validity >= parameters.validity_output_threshold
                        })
                        .map(|hypothesis| hypothesis.position())
                        .collect();
                    project_to_image(
                        &output_balls,
                        &camera,
                        image_size,
                        field_dimensions.ball_radius,
                    )
                })
            })
            .await?;

        ball_position_pub
            .publish(node.clock().now(), &output.filtered_ball)
            .await?;
        hypothetical_ball_positions_pub
            .publish(node.clock().now(), &output.hypothetical_ball_positions)
            .await?;
    }
}

fn camera_is_recent(frame_time: Time, camera_time: Time, tolerance: Duration) -> bool {
    frame_time.abs_diff(camera_time) <= tolerance
}

fn predict_hypotheses_from_odometry(
    ball_filter: &mut BallFilter,
    time: Time,
    odometry_pose: Pose2<Odometry>,
    last_odometry: &mut Option<Pose2<Odometry>>,
    last_prediction_time: &mut Option<Time>,
    filter_parameters: &BallFilterParameters,
) {
    let last_to_current = match *last_odometry {
        None => Isometry2::identity(),
        Some(previous_odometry) => odometry::previous_to_current(previous_odometry, odometry_pose),
    };
    let delta_time =
        last_prediction_time.map_or(Duration::ZERO, |last_time| time.duration_since(last_time));
    *last_odometry = Some(odometry_pose);
    *last_prediction_time = Some(time);

    ball_filter
        .hypotheses
        .retain(|hypothesis| hypothesis.validity > filter_parameters.validity_discard_threshold);

    ball_filter.predict(
        delta_time,
        last_to_current,
        filter_parameters.velocity_decay_factor,
        Matrix4::from_diagonal(&filter_parameters.noise.process_noise_moving),
        Matrix2::from_diagonal(&filter_parameters.noise.process_noise_resting),
        filter_parameters.log_likelihood_of_zero_velocity_threshold,
    );
}

fn advance_all_hypotheses(
    ball_filter: &mut BallFilter,
    assignment_solver: &mut AssignmentSolver,
    time: Time,
    ball_percepts: &[BallPercept],
    (camera_matrix, image_size): (&CameraMatrix<Ground, Pixel>, Vector2<Pixel>),
    filter_parameters: &BallFilterParameters,
    field_dimensions: &FieldDimensions,
) -> Result<()> {
    ball_filter
        .hypotheses
        .retain(|hypothesis| hypothesis.validity > filter_parameters.validity_discard_threshold);

    ball_filter.decay_hypotheses(|hypothesis| {
        decide_validity_decay_for_hypothesis(
            hypothesis,
            camera_matrix,
            image_size,
            field_dimensions.ball_radius,
            filter_parameters,
        )
    });

    if !ball_percepts.is_empty() {
        let match_matrix =
            mahalanobis_matrix_of_hypotheses_and_percepts(&ball_filter.hypotheses, ball_percepts);

        let assignment = assignment_solver
            .solve(
                gated_assignment_scores(&match_matrix, filter_parameters.maximum_matching_cost)
                    .view(),
                Objective::Maximize,
            )
            .wrap_err("failed to solve ball assignment")?;

        let mut used_percepts = vec![];

        for (hypothesis_index, (hypothesis, &assigned_percept)) in ball_filter
            .hypotheses
            .iter_mut()
            .zip(assignment.iter())
            .enumerate()
        {
            if let Some(percept_index) =
                assigned_percept.filter(|&index| index < ball_percepts.len())
            {
                let score = match_matrix[(hypothesis_index, percept_index)];
                let validity_increase = score.exp();
                let percept = ball_percepts[percept_index];
                used_percepts.push(percept_index);
                hypothesis.update(time, percept.percept_in_ground, validity_increase);
            }
        }

        let unused_percepts = {
            let mut all_percepts = ball_percepts.to_vec();
            used_percepts.sort_unstable();
            for index in used_percepts.into_iter().rev() {
                all_percepts.remove(index);
            }
            all_percepts
        };

        for percept in unused_percepts {
            ball_filter.spawn(
                time,
                percept.percept_in_ground,
                Matrix4::from_diagonal(&filter_parameters.noise.initial_covariance),
            );
        }
    }

    Ok(())
}

fn remove_invalid_and_merge_hypotheses(
    ball_filter: &mut BallFilter,
    time: Time,
    filter_parameters: &BallFilterParameters,
    field_dimensions: &FieldDimensions,
) {
    let is_hypothesis_valid = |hypothesis: &BallHypothesis| {
        let ball = hypothesis.position();
        let Some(duration_since_last_observation) = ball.age_at(time) else {
            return false;
        };
        let validity_high_enough =
            hypothesis.validity >= filter_parameters.validity_discard_threshold;
        is_ball_within_field_range(ball, field_dimensions)
            && validity_high_enough
            && duration_since_last_observation < filter_parameters.hypothesis_timeout
    };

    let should_merge_hypotheses =
        |hypothesis1: &BallHypothesis, hypothesis2: &BallHypothesis| match (
            &hypothesis1.mode,
            &hypothesis2.mode,
        ) {
            (BallMode::Resting(ball1), BallMode::Resting(ball2)) => {
                (ball1.mean - ball2.mean).norm() < filter_parameters.hypothesis_merge_distance
            }
            _ => false,
        };

    ball_filter.remove_hypotheses(is_hypothesis_valid, should_merge_hypotheses);
    ball_filter
        .hypotheses
        .sort_unstable_by(|a, b| b.validity.total_cmp(&a.validity));
    ball_filter
        .hypotheses
        .truncate(filter_parameters.maximum_number_of_hypotheses);
}

fn hypothetical_ball_positions(
    ball_filter: &BallFilter,
    validity_limit: f32,
) -> Vec<HypotheticalBallPosition<Ground>> {
    ball_filter
        .hypotheses
        .iter()
        .filter_map(|hypothesis| {
            if hypothesis.validity < validity_limit {
                Some(HypotheticalBallPosition {
                    position: hypothesis.position().position,
                    validity: hypothesis.validity,
                })
            } else {
                None
            }
        })
        .collect()
}

/// Gate before assignment: an impossible pair must not consume a percept that
/// another hypothesis could use. Each row can instead select an unmatched column.
/// Unmatched tracks already receive visibility decay; an unrelated detection is
/// not additional evidence against a track hidden behind another robot.
fn gated_assignment_scores(scores: &Array2<f32>, maximum_cost: f32) -> Array2<f32> {
    Array2::from_shape_fn(
        (scores.nrows(), scores.ncols() + scores.nrows()),
        |(row, column)| {
            if column >= scores.ncols() {
                -(maximum_cost + 1.0)
            } else if -scores[(row, column)] > maximum_cost {
                f32::NEG_INFINITY
            } else {
                scores[(row, column)]
            }
        },
    )
}

fn mahalanobis_matrix_of_hypotheses_and_percepts(
    hypotheses: &[BallHypothesis],
    percepts: &[BallPercept],
) -> Array2<f32> {
    Array2::from_shape_fn((hypotheses.len(), percepts.len()), |(i, j)| {
        let hypothesis = &hypotheses[i];
        let percept = &percepts[j];
        let ball = hypothesis.position();

        let residual = percept.percept_in_ground.mean - ball.position.inner.coords;
        let covariance = hypothesis.position_covariance();

        let mahalanobis_distance = residual.dot(
            &covariance
                .cholesky()
                .expect("covariance not invertible")
                .solve(&residual),
        );

        -mahalanobis_distance
    })
}

fn project_detected_balls(
    detections: &[Object<RobocupObjectLabel>],
    camera_matrix: &CameraMatrix<Ground, Pixel>,
    parameters: &BallFilterParameters,
    ball_radius: f32,
) -> Vec<BallPercept> {
    detections
        .iter()
        .filter_map(|detection| {
            if detection.label != RobocupObjectLabel::Ball {
                return None;
            }
            if detection.bounding_box.confidence < parameters.ball_confidence_threshold {
                return None;
            }

            let area = detection.bounding_box.area;
            let center = area.center();
            let (position, jacobian) = camera_matrix
                .back_project_to_z_with_jacobian(center, ball_radius)
                .ok()?;

            let detected_ball_radius =
                (area.max.x() - area.min.x()).min(area.max.y() - area.min.y()) / 2.0;

            let pixel_variances = parameters
                .noise
                .detection_noise
                .inner
                .map(|x| (detected_ball_radius * x).powi(2));
            if !pixel_variances.iter().all(|v| v.is_finite() && *v >= 0.0) {
                return None;
            }
            let covariance =
                jacobian * Matrix2::from_diagonal(&pixel_variances) * jacobian.transpose();
            if !covariance.iter().all(|v| v.is_finite()) {
                return None;
            }

            Some(BallPercept {
                percept_in_ground: MultivariateNormalDistribution {
                    mean: position.xy().inner.coords,
                    covariance,
                },
                image_location: Circle::new(center, detected_ball_radius),
            })
        })
        .collect()
}

fn decide_validity_decay_for_hypothesis(
    hypothesis: &BallHypothesis,
    camera_matrix: &CameraMatrix<Ground, Pixel>,
    image_size: Vector2<Pixel>,
    ball_radius: f32,
    configuration: &BallFilterParameters,
) -> f32 {
    let is_ball_in_view = is_visible_to_camera(
        &hypothesis.position(),
        camera_matrix,
        image_size,
        ball_radius,
    );

    match is_ball_in_view {
        true => configuration.visible_validity_exponential_decay_factor,
        false => configuration.hidden_validity_exponential_decay_factor,
    }
}

fn is_ball_within_field_range(
    ball: BallPosition<Ground>,
    field_dimensions: &FieldDimensions,
) -> bool {
    let length = field_dimensions.length + 2.0 * field_dimensions.border_strip_width;
    let width = field_dimensions.width + 2.0 * field_dimensions.border_strip_width;
    ball.position.coords().norm_squared() <= length * length + width * width
}

fn project_to_image(
    filtered_balls: &[BallPosition<Ground>],
    camera_matrix: &CameraMatrix<Ground, Pixel>,
    image_size: Vector2<Pixel>,
    ball_radius: f32,
) -> Vec<Circle<Pixel>> {
    filtered_balls
        .iter()
        .filter_map(|filtered_ball| {
            let (center, radius) = camera_matrix
                .project_sphere(
                    filtered_ball.position.extend(ball_radius),
                    ball_radius,
                    image_size.y(),
                )
                .ok()?;
            Some(Circle::new(center, radius))
        })
        .collect()
}

fn is_visible_to_camera(
    ball: &BallPosition<Ground>,
    camera_matrix: &CameraMatrix<Ground, Pixel>,
    image_size: Vector2<Pixel>,
    ball_radius: f32,
) -> bool {
    let Ok(position_in_image) = camera_matrix.project(ball.position.extend(ball_radius)) else {
        return false;
    };
    (0.0..image_size.x()).contains(&position_in_image.x())
        && (0.0..image_size.y()).contains(&position_in_image.y())
}

#[cfg(test)]
mod tests {
    use filtering::multivariate_normal_distribution::MultivariateNormalDistribution;
    use linear_algebra::point;
    use nalgebra::vector;

    use super::*;

    #[test]
    fn camera_tolerance_is_symmetric_and_inclusive() {
        let frame = Time::from_nanos(100_000_000);
        let tolerance = Duration::from_millis(20);
        for stamp in [80_000_000, 100_000_000, 120_000_000] {
            assert!(camera_is_recent(frame, Time::from_nanos(stamp), tolerance));
        }
        for stamp in [79_999_999, 120_000_001] {
            assert!(!camera_is_recent(frame, Time::from_nanos(stamp), tolerance));
        }
    }

    #[test]
    fn zero_camera_tolerance_requires_matching_source_timestamps() {
        let frame = Time::from_nanos(100_000_000);
        assert!(camera_is_recent(frame, frame, Duration::ZERO));
        for stamp in [
            frame - Duration::from_nanos(1),
            frame + Duration::from_nanos(1),
        ] {
            assert!(!camera_is_recent(frame, stamp, Duration::ZERO));
        }
    }

    #[test]
    fn detection_covariance_uses_ball_center_height() {
        let camera = CameraMatrix::new(
            Isometry3::from_translation(linear_algebra::vector![0.0, 0.0, 1.0]),
            projection::Pinhole::default(),
        );
        let mut parameters = BallFilterParameters::default();
        parameters.noise.detection_noise = linear_algebra::vector![0.5, 1.0];
        let detection = Object {
            label: RobocupObjectLabel::Ball,
            bounding_box: types::bounding_box::BoundingBox {
                area: geometry::rectangle::Rectangle {
                    min: point![0.0, 0.0],
                    max: point![4.0, 4.0],
                },
                confidence: 1.0,
            },
        };

        let percepts = project_detected_balls(&[detection], &camera, &parameters, 0.25);
        // Unit focal lengths give 1.25 meters per pixel at the ball center.
        assert_eq!(
            percepts[0].percept_in_ground.covariance,
            Matrix2::from_diagonal(&vector![1.0, 4.0]) * 1.25_f32.powi(2)
        );
    }

    #[test]
    fn visibility_uses_camera_image_dimensions() {
        let image_size = linear_algebra::vector![640.0, 544.0];
        let intrinsic = projection::Pinhole::from_normalized(
            nalgebra::vector![0.5, 0.5],
            nalgebra::point![0.5, 0.5],
            image_size,
        );
        let matrix = CameraMatrix::new(
            Isometry3::from_translation(linear_algebra::vector![0.0, 0.0, 1.0]),
            intrinsic,
        );
        let position = matrix
            .back_project_to_z(point![320.0, 520.0], 0.105)
            .unwrap()
            .xy();
        let ball = BallPosition {
            position,
            velocity: linear_algebra::Vector2::zeros(),
            last_seen: Time::zero(),
        };
        assert!(is_visible_to_camera(&ball, &matrix, image_size, 0.105));
        assert!(!is_visible_to_camera(
            &ball,
            &matrix,
            linear_algebra::vector![640.0, 480.0],
            0.105
        ));
    }

    #[test]
    fn impossible_pairs_cannot_consume_a_valid_percept() {
        let mut ball_filter = BallFilter {
            hypotheses: [0.0, 0.4]
                .map(|x| BallHypothesis {
                    mode: BallMode::Moving(MultivariateNormalDistribution {
                        mean: nalgebra::vector![x, 0.0, 0.0, 0.0],
                        covariance: Matrix4::identity(),
                    }),
                    last_seen: Time::zero(),
                    validity: 2.0,
                })
                .to_vec(),
        };
        let percepts = [0.1, -0.2].map(|x| BallPercept {
            percept_in_ground: MultivariateNormalDistribution {
                mean: vector![x, 0.0],
                covariance: Matrix2::identity(),
            },
            image_location: Circle::new(point![0.0, 0.0], 1.0),
        });
        let parameters = BallFilterParameters {
            maximum_matching_cost: 0.02,
            maximum_matching_cost_validity_penalty_factor: 0.5,
            validity_discard_threshold: 0.0,
            hidden_validity_exponential_decay_factor: 1.0,
            noise: types::parameters::BallFilterNoise {
                initial_covariance: nalgebra::Vector4::repeat(1.0),
                ..Default::default()
            },
            ..Default::default()
        };
        let time = Time::from_nanos(1_000_000_000);
        // Ungated costs are [[0.01, 0.04], [0.09, 0.36]]. Minimizing
        // their sum picks two forbidden pairs instead of the valid 0.01 pair.
        advance_all_hypotheses(
            &mut ball_filter,
            &mut AssignmentSolver::default(),
            time,
            &percepts,
            None,
            &parameters,
            &FieldDimensions::SPL_2025,
        )
        .unwrap();
        assert_eq!(ball_filter.hypotheses[0].last_seen, time);
        assert!(ball_filter.hypotheses[0].validity > 2.0);
        assert_eq!(ball_filter.hypotheses[1].last_seen, Time::zero());
        assert_eq!(ball_filter.hypotheses[1].validity, 2.0);
        assert_eq!(ball_filter.hypotheses.len(), 3); // Only the unused percept spawns.
    }

    #[test]
    fn rejected_pairs_cannot_steal_a_valid_assignment() {
        // A full assignment would prefer the two 0.2-cost pairs, then reject
        // both. The only feasible observation belongs to the first track.
        let scores = ndarray::array![[-0.1, -0.2], [-0.2, -100.0]];
        let scores = gated_assignment_scores(&scores, 0.15);
        let mut solver = AssignmentSolver::default();
        let assignment = solver.solve(scores.view(), Objective::Maximize).unwrap();
        assert_eq!(assignment[0], Some(0));
        assert!(assignment[1].unwrap() >= 2);
    }

    #[test]
    fn forbidden_pairs_leave_every_track_unmatched() {
        let scores = gated_assignment_scores(&ndarray::array![[-1.0], [-2.0], [-3.0]], 0.5);
        let mut solver = AssignmentSolver::default();
        let assignment = solver.solve(scores.view(), Objective::Maximize).unwrap();
        assert_eq!(assignment.len(), 3);
        assert!(
            assignment
                .iter()
                .all(|index| index.is_some_and(|index| index >= 1))
        );
    }

    #[test]
    fn hypothesis_update_matching() {
        let hypothesis1 = BallHypothesis {
            mode: BallMode::Moving(MultivariateNormalDistribution {
                mean: nalgebra::vector![0.0, 1.0, 0.0, 0.0],
                covariance: Matrix4::identity(),
            }),
            last_seen: Time::zero(),
            validity: 0.0,
        };
        let hypothesis2 = BallHypothesis {
            mode: BallMode::Moving(MultivariateNormalDistribution {
                mean: nalgebra::vector![0.0, -1.0, 0.0, 0.0],
                covariance: Matrix4::identity(),
            }),
            last_seen: Time::zero(),
            validity: 0.0,
        };

        let percept1 = BallPercept {
            percept_in_ground: MultivariateNormalDistribution {
                mean: vector![0.0, 0.4],
                covariance: Matrix2::identity(),
            },
            image_location: Circle::new(point![0.0, 0.0], 1.0),
        };
        let percept2 = BallPercept {
            percept_in_ground: MultivariateNormalDistribution {
                mean: vector![0.0, -0.6],
                covariance: Matrix2::identity(),
            },
            image_location: Circle::new(point![0.0, 0.0], 1.0),
        };

        let hypotheses = vec![hypothesis1, hypothesis2];
        let percepts = vec![percept1, percept2];

        let costs = mahalanobis_matrix_of_hypotheses_and_percepts(&hypotheses, &percepts);
        let mut solver = AssignmentSolver::default();
        let assignment = solver.solve(costs.view(), Objective::Maximize).unwrap();

        let percept_of_hypothesis1 = assignment[0].unwrap();
        assert_eq!(percept_of_hypothesis1, 0);

        let percept_of_hypothesis2 = assignment[1].unwrap();
        assert_eq!(percept_of_hypothesis2, 1);

        assert_eq!(assignment.len(), 2);
        assert_eq!(assignment.iter().flatten().count(), 2);
    }
}

#[cfg(test)]
mod odometry_pose_tests {
    use coordinate_systems::Odometry;
    use linear_algebra::{Pose2, point};
    use ros_z::time::Time;
    use types::parameters::BallFilterParameters;

    use super::*;

    #[test]
    fn odometry_pose_prediction_updates_last_pose() {
        let mut ball_filter = BallFilter::default();
        let mut last_odometry = None;
        let mut last_prediction_time = None;
        let parameters = BallFilterParameters::default();

        predict_hypotheses_from_odometry(
            &mut ball_filter,
            Time::from_nanos(1_000_000_000),
            Pose2::<Odometry>::new(point![<Odometry>, 0.0, 0.0], 0.0),
            &mut last_odometry,
            &mut last_prediction_time,
            &parameters,
        );

        predict_hypotheses_from_odometry(
            &mut ball_filter,
            Time::from_nanos(1_010_000_000),
            Pose2::<Odometry>::new(point![<Odometry>, 1.0, 0.0], 0.0),
            &mut last_odometry,
            &mut last_prediction_time,
            &parameters,
        );

        assert!(last_odometry.is_some());
        assert_eq!(last_prediction_time, Some(Time::from_nanos(1_010_000_000)));
    }
}
