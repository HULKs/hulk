use coordinate_systems::{Field, Ground};
use linear_algebra::{Isometry2, Point2, distance_squared};
use ros_z::time::Time;
use search_heatmap::{Heatmap, SearchOccluder, ball_position_in_field};
use std::time::Duration;
use types::{
    ball_position::BallPosition,
    field_dimensions::FieldDimensions,
    filtered_game_controller_state::FilteredGameControllerState,
    obstacles::{Obstacle, ObstacleKind},
    parameters::SearchSuggestorParameters,
    primary_state::PrimaryState,
};

const SIGHTINGS_TO_RESET_HEATMAP: u8 = 3;
const MAX_INTERVAL_BETWEEN_SIGHTINGS: Duration = Duration::from_millis(200);
const MAX_DISTANCE_BETWEEN_SIGHTINGS: f32 = 1.0;

#[derive(Default)]
pub(crate) struct BallSightingStreak {
    last_sighting: Option<(Point2<Field>, Time)>,
    consecutive_sightings: u8,
}

impl BallSightingStreak {
    pub(crate) fn observe(
        &mut self,
        sighting: Option<(Point2<Field>, Time)>,
    ) -> Option<Point2<Field>> {
        let Some((position, last_seen)) = sighting else {
            self.consecutive_sightings = 0;
            return None;
        };
        if let Some((previous_position, previous_time)) = self.last_sighting {
            // Predictions keep the timestamp of their last measurement.
            if last_seen <= previous_time {
                return None;
            }
            if last_seen.duration_since(previous_time) > MAX_INTERVAL_BETWEEN_SIGHTINGS
                || distance_squared(previous_position, position)
                    > MAX_DISTANCE_BETWEEN_SIGHTINGS.powi(2)
            {
                self.consecutive_sightings = 0;
            }
        }
        self.last_sighting = sighting;
        self.consecutive_sightings = self.consecutive_sightings.saturating_add(1);
        (self.consecutive_sightings >= SIGHTINGS_TO_RESET_HEATMAP).then_some(position)
    }
}

pub(crate) fn observe_local_ball(
    ball_position: Option<BallPosition<Ground>>,
    ground_to_field: Option<Isometry2<Ground, Field>>,
    field_dimensions: FieldDimensions,
    last_ball_position: &mut Option<(Point2<Field>, Time)>,
    current_ball_position: &mut Option<Point2<Field>>,
) -> Option<(Point2<Field>, Time)> {
    let sighting = ball_position.zip(ground_to_field).and_then(|(ball, pose)| {
        let position = pose * ball.position;
        ball_position_in_field(field_dimensions, position).then_some((position, ball.last_seen))
    });
    *current_ball_position = sighting.map(|(position, _)| position);
    if sighting.is_some() {
        *last_ball_position = sighting;
    }
    sighting
}

pub(crate) struct PriorityUpdate<'a> {
    pub heatmap: &'a mut Heatmap,
    pub field_dimensions: FieldDimensions,
    pub parameters: &'a SearchSuggestorParameters,
    pub latest_filtered_game_controller_state: &'a Option<FilteredGameControllerState>,
    pub primary_state: Option<&'a PrimaryState>,
    pub last_ball_position: Option<(Point2<Field>, Time)>,
    pub current_ball_position: Option<Point2<Field>>,
    pub ball_was_seen: bool,
    pub is_playing: bool,
    pub entered_playing: bool,
    pub ground_to_field: Option<Isometry2<Ground, Field>>,
    pub obstacles: Option<&'a [Obstacle]>,
    pub head_yaw: f32,
    pub now: Time,
    pub elapsed_since_last_priority_update: Duration,
}

pub(crate) fn update_priorities(input: PriorityUpdate<'_>) {
    let PriorityUpdate {
        heatmap,
        field_dimensions,
        parameters,
        latest_filtered_game_controller_state,
        primary_state,
        last_ball_position,
        current_ball_position,
        ball_was_seen,
        is_playing,
        entered_playing,
        ground_to_field,
        obstacles,
        head_yaw,
        now,
        elapsed_since_last_priority_update,
    } = input;
    let restart_regenerated = latest_filtered_game_controller_state.as_ref().is_some_and(
        |filtered_game_controller_state| {
            heatmap.regenerate_restart_hypotheses(
                filtered_game_controller_state,
                field_dimensions,
                elapsed_since_last_priority_update.as_secs_f32()
                    / parameters.rule_priority_rise_time.as_secs_f32(),
            )
        },
    );
    if !restart_regenerated
        && let (Some(filtered_game_controller_state), Some(primary_state)) = (
            latest_filtered_game_controller_state.as_ref(),
            primary_state,
        )
    {
        heatmap.update_with_rule_ball(
            filtered_game_controller_state,
            field_dimensions,
            *primary_state,
            parameters,
            elapsed_since_last_priority_update,
        );
    }

    if !restart_regenerated
        && is_playing
        && current_ball_position.is_none()
        && let Some((last_ball_position, last_seen)) = last_ball_position
    {
        heatmap.increase_around_last_ball(
            field_dimensions,
            last_ball_position,
            if entered_playing {
                Duration::ZERO
            } else {
                elapsed_since_last_priority_update
            },
            now.duration_since(last_seen),
            parameters,
        );
    }

    if current_ball_position.is_none()
        && !ball_was_seen
        && let Some(ground_to_field) = ground_to_field
    {
        let occluders = search_occluders_from_obstacles(obstacles.unwrap_or(&[]), ground_to_field);
        if head_yaw.is_finite() {
            heatmap.decay_tiles_in_robot_fov_with_occluders(
                field_dimensions,
                ground_to_field,
                head_yaw,
                elapsed_since_last_priority_update,
                parameters,
                &occluders,
            );
        }
    }

    if let Some(current_ball_position) = current_ball_position {
        heatmap.set_known_ball_position(field_dimensions, current_ball_position);
    }

    heatmap.clamp_values();
}

fn search_occluders_from_obstacles(
    obstacles: &[Obstacle],
    ground_to_field: Isometry2<Ground, Field>,
) -> Vec<SearchOccluder> {
    obstacles
        .iter()
        .filter(|obstacle| obstacle.kind != ObstacleKind::Ball)
        .map(|obstacle| SearchOccluder {
            center: ground_to_field * obstacle.position,
            radius: obstacle
                .radius_at_foot_height
                .max(obstacle.radius_at_hip_height),
        })
        .filter(|occluder| {
            occluder.center.x().is_finite()
                && occluder.center.y().is_finite()
                && occluder.radius.is_finite()
                && occluder.radius > 0.0
        })
        .collect()
}
