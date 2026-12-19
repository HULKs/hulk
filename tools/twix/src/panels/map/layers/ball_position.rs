use std::{sync::Arc, time::Duration};

use color_eyre::Result;
use eframe::epaint::Color32;

use coordinate_systems::{Field, Ground, Robot};
use linear_algebra::Isometry3;
use ros_z_debug::{
    RetentionPolicy, SampleRecord, TopicObservation,
    query::{TimeEncoding, TimeProjection},
};
use types::field_dimensions::FieldDimensions;
use types::localization::{
    LocalizationEstimate, LocalizationStatus, MAX_GROUND_POSE_TIME_DISTANCE,
};
use types::time_wrapper::TimeWrapper;
use types::world_state::{BallSource, BallState};

use crate::{
    backend::RobotBackend,
    panels::{
        map::{ground_to_field_at, layer::Layer},
        map_observation::latched_policy,
    },
};
use twix_visualization::twix_painter::TwixPainter;

pub struct BallPosition {
    ball_state: TopicObservation<Option<BallState>>,
    localization: TopicObservation<LocalizationEstimate>,
    status: TopicObservation<LocalizationStatus>,
    ground: TopicObservation<TimeWrapper<Option<Isometry3<Ground, Robot>>>>,
    ball_position: TopicObservation<Option<types::ball_position::BallPosition<Ground>>>,
    team_ball: TopicObservation<Option<types::ball_position::BallPosition<Field>>>,
}

impl Layer<Field> for BallPosition {
    const NAME: &'static str = "Ball Position";

    fn new(backend: Arc<RobotBackend>) -> Self {
        let _runtime_handle = backend.runtime_handle().enter();
        let payload_time = TimeProjection::field(".time", TimeEncoding::RosZTime)
            .expect("valid localization timestamp");
        let history = RetentionPolicy::time_window(Duration::from_secs(2)).unwrap();

        let ball_state = backend
            .observer()
            .observe_typed("ball_state")
            .expect("failed to construct ball_state observer")
            .spawn();
        let localization = backend
            .observer()
            .observe_typed("localization/estimate")
            .expect("failed to construct localization observer")
            .projection(payload_time.clone())
            .retention(history)
            .spawn();
        let status = backend
            .observer()
            .observe_typed("localization/status")
            .expect("failed to construct localization status observer")
            .projection(payload_time.clone())
            .policy(latched_policy())
            .spawn();
        let ground = backend
            .observer()
            .observe_typed("ground_to_robot")
            .expect("failed to construct ground_to_robot observer")
            .projection(payload_time)
            .retention(history)
            .spawn();

        let ball_position = backend
            .observer()
            .observe_typed("ball_filter/ball_position")
            .expect("failed to construct ball_position observer")
            .retention(history)
            .spawn();

        let team_ball = backend
            .observer()
            .observe_typed("team_ball")
            .expect("failed to construct team_ball observer")
            .spawn();

        Self {
            ball_state,
            localization,
            status,
            ground,
            ball_position,
            team_ball,
        }
    }

    fn paint(
        &self,
        painter: &TwixPainter<Field>,
        field_dimensions: &FieldDimensions,
    ) -> Result<()> {
        let ball_position = self.ball_position.latest();
        let team_ball = self.team_ball.latest();
        if ball_position.is_none()
            && team_ball.is_none()
            && let Some(sample) = self.ball_state.latest()
        {
            if let Some(ball) = &sample.value {
                painter.ball(
                    ball.ball_in_field,
                    field_dimensions.ball_radius,
                    if ball.source == BallSource::Team {
                        Color32::RED
                    } else {
                        Color32::WHITE
                    },
                );
            }
            return Ok(());
        }
        let status = self.status.latest();
        let ball_pose_at = |time| {
            let status = &status.as_ref()?.value;
            let estimate = &self.localization.get_nearest(time)?.value;
            if estimate.time.abs_diff(time) > MAX_GROUND_POSE_TIME_DISTANCE {
                return None;
            }
            let ground = &self.ground.get_nearest(estimate.time)?.value;
            ground_to_field_at(estimate, status, ground)
        };
        for ball_position_sample in self.ball_position.get_all() {
            let SampleRecord {
                value: Some(ball),
                source_time,
                ..
            } = *ball_position_sample
            else {
                continue;
            };

            let Some(ground_to_field) = ball_pose_at(source_time) else {
                continue;
            };

            painter.circle_filled(
                ground_to_field * ball.position,
                field_dimensions.ball_radius,
                Color32::from_white_alpha(10),
            );
        }

        if let Some(SampleRecord {
            value: Some(ball), ..
        }) = team_ball.as_deref()
        {
            painter.ball(ball.position, field_dimensions.ball_radius, Color32::RED);
        }

        if let Some(SampleRecord {
            value: Some(ball),
            source_time,
            ..
        }) = ball_position.as_deref()
            && let Some(ground_to_field) = ball_pose_at(*source_time)
        {
            painter.ball(
                ground_to_field * ball.position,
                field_dimensions.ball_radius,
                Color32::WHITE,
            );
        }
        Ok(())
    }
}
