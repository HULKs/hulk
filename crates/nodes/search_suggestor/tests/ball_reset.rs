#![recursion_limit = "256"]

use std::{path::Path, sync::Arc, time::Duration};

use color_eyre::Result;
use coordinate_systems::{Field, Ground, Robot};
use hsl_network_messages::PlayerNumber;
use linear_algebra::{Isometry3, Point2, Vector2, point};
use ros_z::{prelude::*, qos::QosDurability};
use types::{
    ball_position::BallPosition,
    field_dimensions::FieldDimensions,
    heatmap::Heatmap,
    localization::{LocalizationEstimate, LocalizationState, PoseEstimate},
    primary_state::PrimaryState,
    time_wrapper::TimeWrapper,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn published_heatmap_and_target_follow_the_confirmed_rolling_ball() -> Result<()> {
    let context = Arc::new(
        ContextBuilder::isolated_for_test()
            .with_parameter_layer(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../etc/parameters/base"),
            )
            .build()
            .await?,
    );
    let fixture = context.create_node("ball_reset_test").build().await?;
    let retained = QosProfile {
        durability: QosDurability::TransientLocal,
        ..Default::default()
    };
    let field_pub = fixture
        .publisher::<FieldDimensions>("field_dimensions")
        .qos(retained)
        .build()
        .await?;
    let player = fixture
        .publisher("player_number")
        .qos(retained)
        .build()
        .await?;
    let keeper = fixture
        .publisher("behavior/goalkeeper_player_number")
        .qos(retained)
        .build()
        .await?;
    let primary = fixture
        .publisher("primary_state")
        .qos(retained)
        .build()
        .await?;
    let ground = fixture.publisher("robot_to_ground").build().await?;
    let pose = fixture.publisher("localization/estimate").build().await?;
    let balls = fixture
        .publisher("ball_filter/ball_position")
        .build()
        .await?;
    let maps = fixture
        .subscriber::<Heatmap>("ball_search_heatmap")
        .build()
        .await?;
    let targets = fixture
        .subscriber::<Option<Point2<Field>>>("suggested_search_position")
        .build()
        .await?;
    // With 28 longitudinal cells all test positions below are exact cell centres.
    let field = FieldDimensions {
        length: 14.0,
        width: 9.0,
        ..FieldDimensions::SPL_2025
    };
    field_pub.publish(fixture.clock().now(), &field).await?;
    player
        .publish(fixture.clock().now(), &PlayerNumber::Two)
        .await?;
    keeper
        .publish(fixture.clock().now(), &PlayerNumber::One)
        .await?;

    primary
        .publish(fixture.clock().now(), &PrimaryState::Playing)
        .await?;
    let mut node = tokio::spawn(search_suggestor::run_boxed(context));
    let publish_localization = async {
        let mut ticks = tokio::time::interval(Duration::from_millis(20));
        loop {
            ticks.tick().await;
            let time = fixture.clock().now();
            ground
                .publish(
                    time,
                    &TimeWrapper {
                        time,
                        inner: Some(Isometry3::<Robot, Ground>::identity()),
                    },
                )
                .await?;
            pose.publish(
                time,
                &LocalizationEstimate {
                    time,
                    epoch: 0,
                    generation: 0,
                    state: LocalizationState::Tracking,
                    robot_to_local: PoseEstimate {
                        pose: Isometry3::identity(),
                        covariance: Default::default(),
                    },
                    robot_to_field: Some(PoseEstimate {
                        pose: Isometry3::identity(),
                        covariance: Default::default(),
                    }),
                },
            )
            .await?;
        }
    };
    let scenario = async {
        let start = fixture.clock().now();
        // Seed an old target, then start a separate series on the other side.
        // The repeated timestamp represents a prediction between sightings.
        for (frame_ms, x, target_x, old_priority) in [
            (0, -3.25, -3.25, 1.0),
            (50, 0.25, -3.25, 1.0),
            (50, 0.25, -3.25, 1.0),
            (150, 0.75, -3.25, 1.0),
            (200, 1.25, 1.25, 0.0),
            (250, 2.25, 2.25, 0.0),
        ] {
            // The pose cache and the ball subscriber receive asynchronously.
            // Re-publish the same measurement until the node reports its cell.
            loop {
                let time = fixture.clock().now();
                balls
                    .publish(
                        time,
                        &Some(BallPosition::<Ground> {
                            position: point![x, 0.25],
                            velocity: Vector2::zeros(),
                            last_seen: start + Duration::from_millis(frame_ms),
                        }),
                    )
                    .await?;
                let map = maps.recv().await?;
                let target = targets.recv().await?;
                if priority_at(&map, field, x) != 1.0 {
                    continue;
                }
                assert_eq!(priority_at(&map, field, -3.25), old_priority);
                assert_eq!(target, Some(point![target_x, 0.25]));
                if frame_ms == 250 {
                    assert_eq!(
                        priority_at(&map, field, 1.25),
                        0.0,
                        "previous confirmed ball cell"
                    );
                }
                break;
            }
        }
        // An invalid estimate ends the series. The visible ball cell now decays,
        // and the selected search target stays at the latest confirmed position.
        let time = fixture.clock().now();
        balls
            .publish(
                time,
                &Some(BallPosition::<Ground> {
                    position: point![f32::NAN, 0.25],
                    velocity: Vector2::zeros(),
                    last_seen: time,
                }),
            )
            .await?;
        loop {
            let map = maps.recv().await?;
            let target = targets.recv().await?;
            if priority_at(&map, field, 2.25) < 1.0 {
                assert!(priority_at(&map, field, 2.25) > 0.4);
                assert_eq!(target, Some(point![2.25, 0.25]));
                break;
            }
        }
        Ok::<_, color_eyre::Report>(())
    };
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(8), scenario) => result??,
        result = publish_localization => return result,
        result = &mut node => panic!("search node exited early: {result:?}"),
    }
    node.abort();
    Ok(())
}

fn priority_at(map: &Heatmap, field: FieldDimensions, x: f32) -> f32 {
    let col = ((x / field.length + 0.5) * map.length as f32) as usize;
    map.values[col * map.width as usize + map.width as usize / 2]
}
