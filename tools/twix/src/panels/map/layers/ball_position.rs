use std::{sync::Arc, time::Duration};

use color_eyre::Result;
use eframe::epaint::Color32;

use coordinate_systems::{Field, Ground, Robot};
use linear_algebra::{Isometry3, Point2};
use ros_z::time::Time;
use ros_z_debug::{
    SampleRecord,
    query::{Frame, FrameQuery, topic},
};
use types::ball_position::BallPosition as Ball;
use types::field_dimensions::FieldDimensions;
use types::localization::{
    LocalizationEstimate, LocalizationStatus, MAX_GROUND_POSE_TIME_DISTANCE,
};
use types::world_state::{BallSource, BallState};

use crate::panels::map::{
    ground_to_field_at,
    layer::{History, Latest, Layer},
};
use twix_visualization::twix_painter::TwixPainter;

pub struct BallPosition {
    ball_state: Latest<Option<BallState>>,
    localization: History<LocalizationEstimate>,
    status: Latest<LocalizationStatus>,
    ground: History<Option<Isometry3<Ground, Robot>>>,
    ball_position: History<Option<Ball<Ground>>>,
    team_ball: Latest<Option<Ball<Field>>>,
}

impl Layer for BallPosition {
    type Space = Field;
    type Dimensions = FieldDimensions;
    const NAME: &'static str = "Ball Position";

    fn new(query: &mut FrameQuery) -> Result<Self> {
        let history = Duration::from_secs(2);
        let margin = MAX_GROUND_POSE_TIME_DISTANCE;
        Ok(Self {
            ball_state: query.include(topic::<Option<BallState>>("ball_state").latest()),
            localization: query.include(
                topic::<LocalizationEstimate>("localization/estimate")
                    .timestamp(".time")?
                    .around(history + margin, margin),
            ),
            status: query.include(
                topic::<LocalizationStatus>("localization/status")
                    .timestamp(".time")?
                    .latched()
                    .latest(),
            ),
            ground: query.include(
                topic::<Option<Isometry3<Ground, Robot>>>("ground_to_robot")
                    .around(history + 2 * margin, 2 * margin),
            ),
            ball_position: query.include(
                topic::<Option<Ball<Ground>>>("ball_filter/ball_position").window(history),
            ),
            team_ball: query.include(topic::<Option<Ball<Field>>>("team_ball").latest()),
        })
    }

    fn paint(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Field>,
        field_dimensions: &FieldDimensions,
    ) -> Result<()> {
        let positions = frame.get(self.ball_position);
        let team_ball = frame.get(self.team_ball);
        if positions.as_ref().is_ok_and(Vec::is_empty)
            && matches!(team_ball, Ok(None))
            && let Some(sample) = frame.get(self.ball_state)?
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
        let local = positions.and_then(|positions| {
            self.paint_trail(frame, painter, field_dimensions.ball_radius, &positions)
        });
        if let Ok(Some(sample)) = &team_ball
            && let Some(ball) = sample.value
        {
            painter.ball(ball.position, field_dimensions.ball_radius, Color32::RED);
        }
        if let Some(position) = local? {
            painter.ball(position, field_dimensions.ball_radius, Color32::WHITE);
        }
        team_ball?;
        Ok(())
    }
}

impl BallPosition {
    fn paint_trail(
        &self,
        frame: &Frame,
        painter: &TwixPainter<Field>,
        radius: f32,
        positions: &[Arc<SampleRecord<Option<Ball<Ground>>>>],
    ) -> ros_z_debug::Result<Option<Point2<Field>>> {
        let Some(latest) = positions.last() else {
            return Ok(None);
        };
        let status = frame.get(self.status)?;
        let estimates = frame.get(self.localization)?;
        let grounds = frame.get(self.ground)?;
        let project = |sample: &SampleRecord<Option<Ball<Ground>>>| {
            let ball = sample.value?;
            let time = sample.source_time;
            let status = &status.as_ref()?.value;
            let estimate = &nearest(&estimates, time)?.value;
            if estimate.time.abs_diff(time) > MAX_GROUND_POSE_TIME_DISTANCE {
                return None;
            }
            let ground = nearest(&grounds, estimate.time)?;
            Some(
                ground_to_field_at(estimate, status, ground.source_time, ground.value)?
                    * ball.position,
            )
        };
        for sample in positions {
            if let Some(position) = project(sample) {
                painter.circle_filled(position, radius, Color32::from_white_alpha(10));
            }
        }

        Ok(project(latest))
    }
}

// Query windows are sorted by effective time. Prefer the earlier sample on a tie.
fn nearest<T>(samples: &[Arc<SampleRecord<T>>], time: Time) -> Option<&SampleRecord<T>> {
    let index = samples.partition_point(|sample| sample.effective_time < time);
    samples[index.saturating_sub(1)..]
        .iter()
        .take(2)
        .min_by_key(|sample| sample.effective_time.abs_diff(time))
        .map(Arc::as_ref)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::tests::raw_sample;
    use ros_z_debug::query::decode_record;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn team_ball_paints_despite_incompatible_local_history() -> Result<()> {
        use crate::{backend::RobotBackend, panels::map::MapInputs};
        use eframe::egui::{self, Rect, pos2};
        use linear_algebra::{point, vector};

        const TIMEOUT: Duration = Duration::from_secs(5);
        let backend =
            RobotBackend::isolated_for_test(tokio::runtime::Handle::current(), "/ball".into())
                .await?;
        let node = backend.node();
        let (mut query, _) = MapInputs::query()?;
        let layer = BallPosition::new(&mut query)?;
        let mut observation = query.observe(&backend.query_connection(), &backend.namespace())?;
        let mut updates = observation.raw().subscribe_updates();
        let team = node
            .publisher::<Option<Ball<Field>>>("/ball/team_ball")
            .build()
            .await?;
        assert!(team.wait_for_subscribers(1, TIMEOUT).await);
        let time = node.clock().now();
        team.publish(
            time,
            &Some(Ball {
                position: point![1.0, 2.0],
                velocity: vector![0.0, 0.0],
                last_seen: time,
            }),
        )
        .await?;
        tokio::time::timeout(TIMEOUT, async {
            loop {
                if let Some(frame) = observation.snapshot()?
                    && frame.get(layer.team_ball)?.is_some()
                {
                    return Ok::<_, color_eyre::Report>(());
                }
                updates.changed().await?;
            }
        })
        .await??;
        let local = node
            .publisher::<u64>("/ball/ball_filter/ball_position")
            .build()
            .await?;
        assert!(local.wait_for_subscribers(1, TIMEOUT).await);
        local.publish(time, &1).await?;
        let frame = tokio::time::timeout(TIMEOUT, async {
            loop {
                if let Some(frame) = observation.snapshot()?
                    && frame.get(layer.team_ball)?.is_some()
                    && frame.get(layer.ball_position).is_err()
                {
                    return Ok::<_, color_eyre::Report>(frame);
                }
                updates.changed().await?;
            }
        })
        .await??;
        assert!(
            frame
                .diagnostics()
                .iter()
                .any(|message| message.contains("ball_filter/ball_position"))
        );
        let output = egui::Context::default().run_ui(Default::default(), |ui| {
            let painter =
                TwixPainter::paint_at(ui, Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0)));
            assert!(
                layer
                    .paint(&frame, &painter, &FieldDimensions::SPL_2025)
                    .is_err()
            );
        });
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Circle(circle) if circle.fill == Color32::RED)));
        Ok(())
    }

    #[test]
    fn trail_matches_projected_timestamps_including_window_edges() {
        let records = [10, 20, 30].map(|time| {
            let sample = raw_sample("/pose", time as u64, time, 40 - time, &time);
            decode_record::<i64>(&sample.record, &sample.topic).unwrap()
        });
        for (time, expected) in [(0, 10), (15, 10), (16, 20), (30, 30), (40, 30)] {
            assert_eq!(
                nearest(&records, Time::from_nanos(time)).unwrap().value,
                expected
            );
        }
        assert!(nearest::<i64>(&[], Time::zero()).is_none());
    }
}
