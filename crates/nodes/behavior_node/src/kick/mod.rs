mod geometry;
pub mod strategy;

use ::geometry::Distance;
use coordinate_systems::{Field, Ground};
use linear_algebra::{Isometry2, Orientation2, Point2, Vector2, vector};
use types::{
    behavior_tree::Status,
    field_dimensions::Half,
    motion_command::{BodyMotion, HeadMotion, ImageRegion, MotionCommand},
    motion_type::MotionType,
};

use crate::{
    action,
    actions::stand,
    behavior_tree::Node,
    condition,
    conditions::{
        has_more_than_unpenalized_players, hulks_is_kicking_team, is_ball_interception_candidate,
        is_kickoff,
    },
    negation,
    node::Blackboard,
    selection, sequence,
    substates::is_in_sub_state,
    subtree,
    switch_motion_type::{is_allowed_to_switch, is_last_motion_type, switch_motion_type},
    walk::walk_to_ball,
};

use self::{
    geometry::{goal_mouth, reachable_openings},
    strategy::{BallAction, QuickKickReason},
};

pub fn kick_subtree() -> Node<Blackboard> {
    switch_motion_type(
        MotionType::Kick,
        selection!(
            sequence!(
                condition!(is_kickoff),
                negation!(condition!(is_in_sub_state)),
                condition!(hulks_is_kicking_team),
                condition!(has_more_than_unpenalized_players, 2),
                action!(kick),
                action!(configure_kickoff_kick)
            ),
            subtree!(continue_kick_subtree),
            sequence!(
                negation!(condition!(is_last_motion_type, MotionType::Kick)),
                action!(kick),
                subtree!(kick_target_subtree),
                subtree!(kick_strength_subtree)
            ),
            sequence!(action!(clear_ball_action), action!(stand))
        ),
        subtree!(kick_alternatives_subtree),
    )
}

pub fn kick_alternatives_subtree() -> Node<Blackboard> {
    selection!(
        sequence!(
            condition!(is_last_motion_type, MotionType::Walk),
            action!(walk_to_ball)
        ),
        action!(stand)
    )
}

pub fn kick(blackboard: &mut Blackboard) -> Status {
    blackboard.kick_target = None;
    if let Some(ground_to_field) = &blackboard.world_state.robot.ground_to_field
        && let Some(ball_in_ground) = kick_ball_position_in_ground(blackboard, ground_to_field)
    {
        blackboard.body_motion = Some(BodyMotion::Kick {
            ball_position: ball_in_ground,
            ball_velocity: blackboard
                .world_state
                .ball
                .map_or(Vector2::zeros(), |ball| ball.ball_in_ground_velocity),
            target_speed: blackboard.parameters.kicking.target_speed,
            soft: blackboard.parameters.kicking.soft,
            quick: blackboard.parameters.kicking.quick,
            kick_direction: Default::default(),
            strong: false,
        });
        blackboard.head_motion = Some(HeadMotion::LookAt {
            target: ball_in_ground,
            height_above_ground: blackboard.field_dimensions.ball_radius,
            image_region_target: ImageRegion::Center,
        });

        Status::Success
    } else {
        Status::Failure
    }
}

pub(crate) fn prepare_kick_subtree() -> Node<Blackboard> {
    sequence!(
        action!(kick),
        selection!(
            negation!(condition!(is_last_motion_type, MotionType::Kick)),
            action!(use_last_kick_settings)
        )
    )
}

fn kick_target_subtree() -> Node<Blackboard> {
    selection!(
        sequence!(condition!(is_in_sub_state), action!(aim_at_goal_center)),
        sequence!(
            action!(refine_shot),
            selection!(
                sequence!(
                    condition!(is_urgent_shot),
                    action!(use_quick_kick),
                    action!(aim_at_opening)
                ),
                sequence!(
                    condition!(is_ball_interception_candidate),
                    action!(intercept),
                    action!(record_interception)
                ),
                action!(aim_at_opening)
            )
        ),
        sequence!(
            action!(select_quick_fallback),
            action!(use_quick_kick),
            action!(aim_at_goal_center)
        )
    )
}

fn refine_shot(blackboard: &mut Blackboard) -> Status {
    let Some(BallAction::Shoot { opening, urgent }) = blackboard.ball_action else {
        return Status::Failure;
    };
    let (Some(BodyMotion::Kick { ball_position, .. }), Some(ground_to_field)) = (
        &blackboard.body_motion,
        blackboard.world_state.robot.ground_to_field,
    ) else {
        return Status::Failure;
    };
    let ball = ground_to_field * *ball_position;
    let best = reachable_openings(blackboard, ball, opening)
        .max_by(|(_, first_angle), (_, second_angle)| first_angle.total_cmp(second_angle));
    let Some((opening, _)) = best else {
        return Status::Failure;
    };
    blackboard.ball_action = Some(BallAction::Shoot { opening, urgent });
    Status::Success
}

fn is_urgent_shot(blackboard: &mut Blackboard) -> bool {
    matches!(
        blackboard.ball_action,
        Some(BallAction::Shoot { urgent: true, .. })
    )
}

fn aim_at_opening(blackboard: &mut Blackboard) -> Status {
    let Some(BallAction::Shoot { opening, .. }) = blackboard.ball_action else {
        return Status::Failure;
    };
    apply_kick_target(blackboard, opening.center())
}

fn aim_at_goal_center(blackboard: &mut Blackboard) -> Status {
    let center = goal_mouth(&blackboard.field_dimensions, Half::Opponent).center();
    apply_kick_target(blackboard, center)
}

fn record_interception(blackboard: &mut Blackboard) -> Status {
    blackboard.ball_action = Some(BallAction::Intercept);
    blackboard.last_kick_target = None;
    Status::Success
}

fn select_quick_fallback(blackboard: &mut Blackboard) -> Status {
    if !matches!(blackboard.ball_action, Some(BallAction::QuickKick { .. })) {
        blackboard.ball_action = Some(BallAction::QuickKick {
            reason: QuickKickReason::NoUsablePlan,
        });
    }
    Status::Success
}

fn use_quick_kick(blackboard: &mut Blackboard) -> Status {
    let Some(BodyMotion::Kick { quick, .. }) = &mut blackboard.body_motion else {
        return Status::Failure;
    };
    *quick = true;
    Status::Success
}

pub(crate) fn continue_kick_subtree() -> Node<Blackboard> {
    sequence!(
        condition!(is_last_motion_type, MotionType::Kick),
        action!(kick),
        action!(use_last_kick_settings),
        selection!(
            sequence!(
                condition!(was_intercepting),
                condition!(is_ball_interception_candidate),
                action!(intercept)
            ),
            sequence!(
                selection!(
                    negation!(condition!(is_allowed_to_switch)),
                    condition!(is_last_kick_target_valid)
                ),
                selection!(
                    action!(restore_kick_target),
                    action!(restore_kick_direction)
                )
            )
        )
    )
}

fn was_intercepting(blackboard: &mut Blackboard) -> bool {
    blackboard.last_ball_action == Some(BallAction::Intercept)
}

fn is_last_kick_target_valid(blackboard: &mut Blackboard) -> bool {
    let Some(target) = blackboard.last_kick_target else {
        return false;
    };
    let Some(BallAction::Shoot { opening, .. }) = blackboard.last_ball_action else {
        return true;
    };
    let (Some(BodyMotion::Kick { ball_position, .. }), Some(ground_to_field)) = (
        &blackboard.body_motion,
        blackboard.world_state.robot.ground_to_field,
    ) else {
        return false;
    };
    let ball = ground_to_field * *ball_position;
    reachable_openings(blackboard, ball, opening)
        .any(|(region, _)| region.0.y() < target.y() && target.y() < region.1.y())
}

fn restore_kick_target(blackboard: &mut Blackboard) -> Status {
    let Some(target) = blackboard.last_kick_target else {
        return Status::Failure;
    };
    apply_kick_target(blackboard, target)
}

fn restore_kick_direction(blackboard: &mut Blackboard) -> Status {
    if let Some(MotionCommand::Kick {
        kick_direction: previous,
        ..
    }) = blackboard.last_motion_command
        && let Some(BodyMotion::Kick { kick_direction, .. }) = &mut blackboard.body_motion
    {
        *kick_direction = previous;
        return Status::Success;
    }
    Status::Failure
}

fn clear_ball_action(blackboard: &mut Blackboard) -> Status {
    blackboard.ball_action = None;
    Status::Success
}

fn configure_kickoff_kick(blackboard: &mut Blackboard) -> Status {
    if let Some(ground_to_field) = blackboard.world_state.robot.ground_to_field
        && let Some(BodyMotion::Kick {
            ball_position,
            target_speed,
            soft,
            quick,
            strong,
            ..
        }) = blackboard.body_motion.as_mut()
    {
        let target = ground_to_field * *ball_position + vector![-1.0, 5.0];
        *target_speed = 1.0;
        *soft = false;
        *quick = true;
        *strong = false;
        return apply_kick_target(blackboard, target);
    }
    Status::Failure
}

pub fn apply_kick_target(
    blackboard: &mut Blackboard,
    target_position_in_field: Point2<Field>,
) -> Status {
    if let Some(ground_to_field) = blackboard.world_state.robot.ground_to_field
        && let Some(BodyMotion::Kick {
            ball_position,
            kick_direction,
            ..
        }) = blackboard.body_motion.as_mut()
    {
        let target_position = ground_to_field.inverse() * target_position_in_field;
        *kick_direction = Orientation2::from_vector(target_position - *ball_position);
        blackboard.kick_target = Some(target_position);
        if blackboard.last_motion_type != Some(MotionType::Kick) {
            blackboard.last_kick_target = Some(target_position_in_field);
        }
        return Status::Success;
    }

    Status::Failure
}

pub fn kick_strength_subtree() -> Node<Blackboard> {
    selection!(
        sequence!(
            condition!(is_target_in_strong_kick_range),
            condition!(allow_strong_kicks),
            action!(use_strong_kick, true)
        ),
        action!(use_strong_kick, false)
    )
}

pub fn is_target_in_strong_kick_range(blackboard: &mut Blackboard) -> bool {
    if blackboard.ball_action == Some(BallAction::Intercept) {
        return false;
    }
    let (Some(target), Some(BodyMotion::Kick { ball_position, .. })) =
        (blackboard.kick_target, &blackboard.body_motion)
    else {
        return false;
    };
    let minimum = blackboard
        .parameters
        .kicking
        .strong_kick_min_target_distance;
    if let Some(transform) = blackboard.world_state.robot.ground_to_field {
        let field = &blackboard.field_dimensions;
        let field_target = transform * target;
        if field_target.x() >= field.length / 2.0
            && field_target.y().abs() <= field.goal_inner_width / 2.0
        {
            return goal_mouth(field, Half::Opponent).distance_to(transform * *ball_position)
                > minimum;
        }
    }
    (target - *ball_position).norm() >= minimum
}

pub fn allow_strong_kicks(blackboard: &mut Blackboard) -> bool {
    blackboard.parameters.kicking.allow_strong_kicks
}

fn use_last_kick_settings(blackboard: &mut Blackboard) -> Status {
    if let Some(MotionCommand::Kick {
        strong: last_strong,
        soft: last_soft,
        quick: last_quick,
        target_speed: last_target_speed,
        ..
    }) = blackboard.last_motion_command
        && let Some(BodyMotion::Kick {
            strong: motion_strong,
            soft,
            quick,
            target_speed,
            ..
        }) = blackboard.body_motion.as_mut()
    {
        *motion_strong = last_strong;
        *soft = last_soft;
        *quick = last_quick;
        *target_speed = last_target_speed;
        return Status::Success;
    }
    Status::Failure
}

pub fn use_strong_kick(blackboard: &mut Blackboard, strong: bool) -> Status {
    if let Some(BodyMotion::Kick {
        strong: motion_strong,
        ..
    }) = blackboard.body_motion.as_mut()
    {
        *motion_strong = strong;

        return Status::Success;
    }
    Status::Failure
}

pub fn intercept(blackboard: &mut Blackboard) -> Status {
    if let Some(BodyMotion::Kick {
        ball_position,
        ball_velocity,
        kick_direction: motion_kick_direction,
        ..
    }) = blackboard.body_motion.as_mut()
    {
        if ball_velocity.norm() < f32::EPSILON {
            return Status::Failure;
        }
        let time_to_closest_approach =
            -(*ball_position).coords().dot(ball_velocity) / ball_velocity.norm_squared();
        if time_to_closest_approach < 0.0 {
            return Status::Failure;
        }

        let interception_point = *ball_position + *ball_velocity * time_to_closest_approach;
        if interception_point.x()
            < blackboard
                .parameters
                .kicking
                .minimum_interception_forward_distance
        {
            return Status::Failure;
        }

        if interception_point.coords().norm()
            > blackboard
                .parameters
                .ball
                .interception
                .maximum_intercept_distance
        {
            return Status::Failure;
        }

        let kick_direction = Orientation2::from_vector(*ball_position - interception_point);
        blackboard.kick_target = Some(*ball_position);
        *motion_kick_direction = kick_direction;
        return Status::Success;
    }
    Status::Failure
}
pub fn set_kick_target_beyond_ball(blackboard: &mut Blackboard) -> Status {
    if let Some(ground_to_field) = blackboard.world_state.robot.ground_to_field
        && let Some(ball_in_ground) = kick_ball_position_in_ground(blackboard, &ground_to_field)
        && let Some(BodyMotion::Kick {
            kick_direction: motion_kick_direction,
            ..
        }) = blackboard.body_motion.as_mut()
    {
        if blackboard.last_motion_type != Some(MotionType::Kick) {
            let Some(direction) = ball_in_ground.coords().try_normalize(f32::EPSILON) else {
                return Status::Failure;
            };
            let kick_target = ground_to_field * (ball_in_ground + direction * 10.0);
            blackboard.last_kick_target = Some(kick_target);
        }

        if let Some(target_in_field) = blackboard.last_kick_target {
            let field_to_ground = ground_to_field.inverse();
            let target_position = field_to_ground * target_in_field;
            let kick_direction = Orientation2::from_vector(target_position - ball_in_ground);

            blackboard.kick_target = Some(target_position);
            *motion_kick_direction = kick_direction;

            return Status::Success;
        }
    }
    Status::Failure
}

fn kick_ball_position_in_ground(
    blackboard: &Blackboard,
    ground_to_field: &Isometry2<Ground, Field>,
) -> Option<Point2<Ground>> {
    blackboard
        .visual_kick_ball_position
        .as_ref()
        .map(|ball| ball.position)
        .or_else(|| {
            blackboard
                .ball
                .as_ref()
                .map(|ball| ground_to_field.inverse() * ball.position)
        })
}
