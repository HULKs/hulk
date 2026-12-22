use coordinate_systems::Field;
use geometry::{Distance, line_segment::LineSegment};
use linear_algebra::point;
use ros_z::Message;
use serde::{Deserialize, Serialize};
use types::{
    behavior_tree::Status, field_dimensions::Half, motion_type::MotionType, obstacles::ObstacleKind,
};

use crate::node::Blackboard;

use super::geometry::{goal_mouth, reachable_openings};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Message)]
pub enum QuickKickReason {
    NearOwnGoal,
    NearOpponentGoal,
    NearbyRobot,
    NoUsablePlan,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Message)]
pub enum BallAction {
    QuickKick {
        reason: QuickKickReason,
    },
    Shoot {
        opening: LineSegment<Field>,
        urgent: bool,
    },
    Intercept,
}

pub fn begin_ball_action_cycle(blackboard: &mut Blackboard) -> Status {
    blackboard.last_ball_action = blackboard.ball_action.take();
    Status::Success
}

pub fn select_ball_action(blackboard: &mut Blackboard) -> Status {
    blackboard.ball_action = choose_ball_action(blackboard);
    if blackboard.ball_action.is_some() {
        Status::Success
    } else {
        Status::Failure
    }
}

fn choose_ball_action(blackboard: &Blackboard) -> Option<BallAction> {
    let ball = blackboard.ball.as_ref()?.position;
    blackboard.world_state.robot.ground_to_field?;
    let previous = blackboard.last_ball_action;
    if blackboard.last_motion_type == Some(MotionType::Kick) {
        return previous;
    }
    let urgent = urgent_kick_reason(blackboard);
    let field = &blackboard.field_dimensions;
    if ball.x().abs() >= field.length / 2.0 || ball.y().abs() >= field.width / 2.0 {
        return urgent.map(|reason| BallAction::QuickKick { reason });
    }

    let parameters = &blackboard.parameters.kicking.strategy;
    let hysteresis = parameters.shot_angle_hysteresis;
    let mut best = None;
    let mut retained = None;
    for (opening, angle) in reachable_openings(blackboard, ball, goal_mouth(field, Half::Opponent))
    {
        if best.is_none_or(|(_, width)| angle > width) {
            best = Some((opening, angle));
        }
        if let Some(BallAction::Shoot { opening: old, .. }) = previous
            && (opening.0.y()..opening.1.y()).contains(&old.center().y())
        {
            retained = Some((opening, angle));
        }
    }
    if let Some((opening, angle)) = best
        && (retained.is_some() || angle > parameters.minimum_shot_angle + hysteresis)
    {
        let opening = retained
            .filter(|(_, width)| angle <= width + hysteresis)
            .map_or(opening, |(opening, _)| opening);
        return Some(BallAction::Shoot {
            opening,
            urgent: urgent.is_some(),
        });
    }
    Some(BallAction::QuickKick {
        reason: urgent.unwrap_or(QuickKickReason::NoUsablePlan),
    })
}

fn urgent_kick_reason(blackboard: &Blackboard) -> Option<QuickKickReason> {
    let ground_to_field = blackboard.world_state.robot.ground_to_field?;
    let robot = ground_to_field * point![0.0, 0.0];
    for (half, reason) in [
        (Half::Own, QuickKickReason::NearOwnGoal),
        (Half::Opponent, QuickKickReason::NearOpponentGoal),
    ] {
        if goal_mouth(&blackboard.field_dimensions, half).distance_to(robot) <= 3.0 {
            return Some(reason);
        }
    }
    let nearby_obstacle = blackboard.world_state.obstacles.iter().any(|obstacle| {
        matches!(
            obstacle.kind,
            ObstacleKind::Robot | ObstacleKind::Person | ObstacleKind::Unknown
        ) && obstacle.position.coords().norm() <= 1.5
    });
    let nearby_teammate = blackboard
        .world_state
        .player_states
        .iter()
        .any(|(number, state)| {
            number != blackboard.player_number
                && state.is_some_and(|state| (state.pose.position() - robot).norm() <= 1.5)
        });
    (nearby_obstacle || nearby_teammate).then_some(QuickKickReason::NearbyRobot)
}
