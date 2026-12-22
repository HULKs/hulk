use coordinate_systems::{Field, Ground};
use geometry::{circle::Circle, line_segment::LineSegment, visibility::visible_segments};
use linear_algebra::{Isometry2, Point2, point, vector};
use types::{
    field_dimensions::{FieldDimensions, Half, Side},
    obstacles::{Obstacle, ObstacleKind},
};

use crate::node::Blackboard;

pub fn goal_mouth(field: &FieldDimensions, half: Half) -> LineSegment<Field> {
    let x = half.sign() * field.length / 2.0;
    LineSegment(
        point![x, -field.goal_inner_width / 2.0],
        point![x, field.goal_inner_width / 2.0],
    )
}

pub(super) fn reachable_openings(
    blackboard: &Blackboard,
    ball: Point2<Field>,
    region: LineSegment<Field>,
) -> impl Iterator<Item = (LineSegment<Field>, f32)> {
    let parameters = &blackboard.parameters.kicking.strategy;
    let range = parameters.maximum_shot_distance;
    let distance_to_goal_line = region.0.x() - ball.x();
    let openings = match blackboard.world_state.robot.ground_to_field {
        Some(transform) if (0.0..range).contains(&distance_to_goal_line) => goal_openings(
            ball,
            transform,
            &blackboard.world_state.obstacles,
            &blackboard.field_dimensions,
            parameters.obstacle_clearance,
        ),
        _ => Vec::new(),
    };
    let reach = (range.powi(2) - distance_to_goal_line.powi(2))
        .max(0.0)
        .sqrt();
    openings.into_iter().filter_map(move |visible| {
        let lower = visible.0.y().max(region.0.y()).max(ball.y() - reach);
        let upper = visible.1.y().min(region.1.y()).min(ball.y() + reach);
        if lower >= upper {
            return None;
        }
        let opening = LineSegment(point![visible.0.x(), lower], point![visible.1.x(), upper]);
        let angle = LineSegment(ball, opening.0).angle(LineSegment(ball, opening.1));
        (angle >= parameters.minimum_shot_angle).then_some((opening, angle))
    })
}

fn goal_openings(
    ball: Point2<Field>,
    ground_to_field: Isometry2<Ground, Field>,
    obstacles: &[Obstacle],
    field: &FieldDimensions,
    clearance: f32,
) -> Vec<LineSegment<Field>> {
    let margin = field.ball_radius + clearance;
    let goal_x = field.length / 2.0;
    let half_width = field.goal_inner_width / 2.0 - margin;
    if ball.x() >= goal_x || half_width <= 0.0 {
        return Vec::new();
    }
    let post_radius = field.goal_post_diameter / 2.0;
    let circles: Vec<_> = obstacles
        .iter()
        .filter(|obstacle| obstacle.kind != ObstacleKind::Ball)
        .map(|obstacle| {
            Circle::new(
                ground_to_field * obstacle.position,
                obstacle.radius_at_foot_height + margin,
            )
        })
        .chain([Side::Left, Side::Right].map(|side| {
            Circle::new(
                field.goal_post(Half::Opponent, side)
                    + vector![post_radius - field.line_width / 2.0, 0.0],
                post_radius + margin,
            )
        }))
        .collect();

    visible_segments(
        ball,
        LineSegment(point![goal_x, -half_width], point![goal_x, half_width]),
        &circles,
    )
}

#[cfg(test)]
mod tests {
    use approx::assert_relative_eq;

    use super::*;

    #[test]
    fn goal_openings_transform_obstacles_and_include_ball_clearance() {
        let field = FieldDimensions::SPL_2025;
        let ball = point![0.0, 0.0];
        let transform: Isometry2<Ground, Field> = Isometry2::new(vector![1.0, -0.5], 0.7);
        let robot = Obstacle::robot(transform.inverse() * point![3.0, 0.0], 0.2, 0.4);
        let ball_obstacle = Obstacle::ball(transform.inverse() * ball, field.ball_radius);
        let openings = goal_openings(ball, transform, &[robot, ball_obstacle], &field, 0.1);
        assert_eq!(openings.len(), 2);
        assert_relative_eq!(openings[0].0.y(), -0.6);
        assert_relative_eq!(openings[1].1.y(), 0.6);
        let shadow_half_width = 4.5 * 0.35 / (9.0_f32 - 0.35_f32.powi(2)).sqrt();
        assert_relative_eq!(openings[0].1.y(), -shadow_half_width, epsilon = 1e-6);
        assert_relative_eq!(openings[1].0.y(), shadow_half_width, epsilon = 1e-6);
    }
}
