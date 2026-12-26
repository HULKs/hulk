mod lifecycle;
mod motion;
mod soccer;

use super::*;
use crate::{bevy_mujoco::SimulationMode, simulation::PhysicsWorker};
use std::{fs, thread, time::Instant};

// Host-only measurements. Associate each return with the body sample that
// prompted it, before asynchronous UDP delivery can change the ordering.
pub(super) struct Report {
    sample: Sample,
    status: game_controller_msgs::StatusMessage,
}

pub(super) struct Sample {
    trunk: [f32; 2],
    ground: [f32; 2],
    previous_ball: Option<nalgebra::Vector2<f32>>,
}

#[derive(Default)]
pub(super) struct FrameHistory {
    pub(super) camera_ball: Option<[f64; 3]>,
    previous_ball: Option<nalgebra::Vector2<f32>>,
}

impl FrameHistory {
    pub(super) fn capture(
        &mut self,
        body: &Observation,
        camera: bool,
        world: Option<&crate::observations::WorldSnapshot>,
    ) -> Sample {
        let ground = body.ground_to_world;
        let previous_ball = self.previous_ball;
        if camera || world.is_some() {
            let ball = self
                .camera_ball
                .take()
                .or_else(|| world?.ball.as_ref().map(|b| b.position));
            self.previous_ball = ball.map(|p| {
                let point = nalgebra::Point3::from(p.map(|v| v as f32));
                ground.inverse_transform_point(&point).coords.xy()
            });
        }
        Sample {
            trunk: body.robot_to_world.translation.vector.xy().into(),
            ground: ground.translation.vector.xy().into(),
            previous_ball,
        }
    }
}

impl Sample {
    pub(super) fn record(
        self,
        driver: &ExternalDriver,
        packets: Option<&wire::MatchOutput>,
    ) -> Result<()> {
        if let (Some(game), Some(packets)) = (&driver.game, packets)
            && !packets.game_controller_return.is_empty()
        {
            let status = game_controller_msgs::StatusMessage::try_from(
                bytes::Bytes::copy_from_slice(&packets.game_controller_return),
            )
            .map_err(|e| color_eyre::eyre::eyre!("invalid status: {e}"))?;
            game.reports.lock().unwrap().push(Report {
                sample: self,
                status,
            });
        }
        Ok(())
    }
}

impl ExternalDriver {
    fn observe(
        &self,
        observer: impl Fn(Time, &Observation, &Control) -> Result<(), String> + Send + Sync + 'static,
    ) {
        assert!(self.observer.set(Box::new(observer)).is_ok());
    }
}

fn configuration() -> Configuration {
    let paths = crate::Paths::test();
    let location = "hsl_middle";
    Configuration {
        referee: crate::RefereeMode::External,
        competition: Default::default(),
        field: crate::FieldConfiguration::load(&paths, location).unwrap(),
        paths,
        router: None,
        location: location.into(),
        robot_count: 1,
        opponent_count: 0,
        profile: crate::Profile::MotionBehavior,
        mcap_enabled: Some(false),
    }
}

fn small_field() -> Configuration {
    let mut config = configuration();
    config.referee = crate::RefereeMode::Automatic;
    config.competition.division = crate::autoref::Division::Small;
    config.location = "hsl_small".into();
    config.field = crate::FieldConfiguration::load(&config.paths, &config.location).unwrap();
    config
}

fn client(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("external")
        .join(name)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_match_inherits_and_validates_simulator_overrides() {
    use crate::parameters::SimulatorParameters;
    use ros_z::prelude::*;
    let mut paths = crate::Paths::test();
    let tmp = tempfile::tempdir().unwrap();
    paths.parameter_root = tmp.path().to_owned();
    let [_, _, location] = paths.parameter_layers("test");
    let mut expected = SimulatorParameters::load(&paths, "test")
        .unwrap()
        .ball
        .clone();
    fs::create_dir_all(&location).unwrap();
    let path = location.join("simulator.json5");
    fs::write(
        &path,
        "{ball: {mass: 0.33}, observations: {pixel_noise_std_dev: 3., seed: 11}}",
    )
    .unwrap();
    expected.mass = 0.33;
    let fixed = SimulatorParameters::load(&paths, "test").unwrap();
    assert_eq!(fixed.ball, expected);
    let context = ContextBuilder::isolated_for_test()
        .with_parameter_layers(paths.parameter_layers("test"))
        .build()
        .await
        .unwrap();
    let node = context.create_node("simulator").build().await.unwrap();
    let native = node
        .bind_parameter_as::<SimulatorParameters>("simulator")
        .unwrap();
    assert_eq!(native.snapshot().typed().ball, expected);
    assert_eq!(fixed.observations.pixel_noise_std_dev, 3.);
    assert_eq!(
        fixed.observations.seed,
        native.snapshot().typed().observations.seed
    );
    fs::write(
        &path,
        "{observations: {detection_dropout_probability: 1.5}}",
    )
    .unwrap();
    assert!(SimulatorParameters::load(&paths, "test").is_err());
    fs::write(path, "{ball: {mass: -1}}").unwrap();
    assert!(SimulatorParameters::load(&paths, "test").is_err());
}

#[test]
fn setup_uses_resolved_geometry_and_team_relative_walk_in_slots() {
    for (_, field) in crate::FieldConfiguration::all() {
        for ball in crate::BallSize::ALL {
            let field = field.clone().with_ball(ball);
            let d = field.dimensions;
            let home = protocol::setup(RobotId::FIRST, &field);
            let away = protocol::setup(
                RobotId {
                    team: crate::TeamId::Opponents,
                    number: 5,
                },
                &field,
            );
            assert_eq!(home.field, away.field);
            assert_eq!(home.walk_in, away.walk_in);
            let geometry = home.field.unwrap();
            assert_eq!(geometry.ball_radius, d.ball_radius);
            assert_eq!(geometry.goal_height, field.goal_height);
            assert_eq!(geometry.goal_inner_width, d.goal_inner_width);
            assert_eq!(geometry.length, d.length);
            assert_eq!(geometry.width, d.width);
            assert_eq!(home.walk_in.len(), 5);
            for (i, p) in home.walk_in.iter().enumerate() {
                let side = if i % 2 == 0 { -1. } else { 1. };
                assert_eq!(p.y, side * d.width / 2.);
                assert!((p.x + d.length / 2. - [0.5, 1.4, 2.3][i / 2]).abs() < 1e-5);
                assert!((p.yaw + side * std::f32::consts::FRAC_PI_2).abs() < 1e-5);
            }
        }
    }
}

#[test]
fn rejects_invalid_commands_before_actuation() {
    let mut packet = wire::Actuators {
        mode: wire::Mode::Custom as i32,
        ..Default::default()
    };
    assert!(protocol::control(packet.clone()).is_err());
    packet.joints.resize(22, Default::default());
    assert!(protocol::control(packet.clone()).is_ok());
    packet.joints[21].tau = f32::NAN;
    assert!(protocol::control(packet.clone()).is_err());
    packet.joints[21].tau = 0.;
    packet.joints[0].kd = -1.;
    assert!(protocol::control(packet.clone()).is_err());
    packet.mode = wire::Mode::Prepare as i32;
    assert!(protocol::control(packet.clone()).is_err());
    packet.joints.clear();
    assert!(protocol::control(packet.clone()).unwrap().command.is_none());
    packet.mode = 2;
    assert!(protocol::control(packet).is_err());
}

#[test]
#[ignore = "requires Python bindings, see external/README.md"]
fn follows_head_targets_with_a_slower_policy() {
    let dir = tempfile::tempdir().unwrap();
    run_external(
        configuration(),
        Duration::from_secs(1),
        &client("head_turn.py"),
        dir.path(),
        None,
    )
    .unwrap();
}

#[test]
#[ignore = "requires Python bindings, see external/README.md"]
fn sends_exactly_one_sample_per_advancing_tick() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("action"), "trace").unwrap();
    run_external(
        configuration(),
        Duration::from_secs(1),
        &client("probe.py"),
        dir.path(),
        None,
    )
    .unwrap();
    let trace = fs::read_to_string(dir.path().join("trace")).unwrap();
    let mut lines = trace.lines();
    assert!(lines.next().unwrap().starts_with("start "));
    for tick in 0..500 {
        let mode = if tick == 0 { 0 } else { 3 };
        assert_eq!(
            lines.next().unwrap(),
            format!("{} {mode} 0", tick * protocol::STEP_NS)
        );
    }
    assert_eq!(lines.next(), Some("stop"));
    assert_eq!(lines.next(), None);
}

#[test]
#[ignore = "requires Python bindings, see external/README.md"]
fn rejects_bad_replies_and_reaps_clients() {
    for (action, message) in [
        ("world", "world access disabled"),
        ("camera", "camera unavailable"),
        ("features", "unknown camera features"),
        ("stale", "expected sequence 1"),
        ("negative", "negative motor gains"),
        ("timeout", "timeout at sequence 1"),
        ("oversized", "invalid reply size"),
        ("disconnect", "failed to read client reply length"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("action"), action).unwrap();
        let error = run_external(
            configuration(),
            Duration::from_millis(4),
            &client("probe.py"),
            dir.path(),
            None,
        )
        .unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains(message) && error.contains("hulks/1"),
            "{action}: {error}"
        );
        #[cfg(target_os = "linux")]
        {
            let trace = fs::read_to_string(dir.path().join("trace")).unwrap();
            let pid = trace.split_whitespace().nth(1).unwrap();
            assert!(
                !Path::new("/proc").join(pid).exists(),
                "client {pid} leaked"
            );
        }
    }
}

#[test]
#[ignore = "requires Python bindings, see external/README.md"]
fn pause_preserves_time_and_reset_replaces_session() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("action"), "trace").unwrap();
    let trace = || fs::read_to_string(dir.path().join("trace")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let config = configuration();
    let driver = runtime
        .block_on(ExternalDriver::start(
            &config,
            &client("probe.py"),
            dir.path(),
            None,
        ))
        .unwrap();
    let team = Team::motion_test(runtime.handle().clone(), config, driver.clone());
    let (_app, physics) = headless::scene(&team, false);
    physics.lock().mode = SimulationMode::Paused;
    let mut worker = PhysicsWorker::start_team(physics.clone(), team.clone());
    let deadline = Instant::now() + Duration::from_secs(8);
    let wait = |worker: &mut PhysicsWorker, condition: &dyn Fn() -> bool| {
        while !condition() {
            assert_eq!(worker.poll(), None);
            assert!(Instant::now() < deadline, "{}", trace());
            thread::sleep(Duration::from_millis(5));
        }
    };
    while !worker.ready() {
        assert_eq!(worker.poll(), None);
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(trace().lines().count(), 1);
    physics.lock().mode = SimulationMode::Running;
    wait(&mut worker, &|| team.now() >= Time::from_nanos(10_000_000));
    physics.lock().mode = SimulationMode::Paused;
    let paused = team.now();
    wait(&mut worker, &|| {
        trace().lines().count() == 1 + paused.as_nanos() as usize / 2_000_000
    });
    let before = trace();
    driver.button_event(1, ButtonEventType::PressDown).unwrap();
    driver.button_event(1, ButtonEventType::PressUp).unwrap();
    thread::sleep(Duration::from_millis(40));
    assert_eq!(before, trace());
    assert_eq!(team.now(), paused);
    physics.lock().mode = SimulationMode::Running;
    wait(&mut worker, &|| team.now() > paused);
    physics.lock().mode = SimulationMode::Paused;
    let reset = team.now();
    worker.reset_robot(RobotId::FIRST);
    wait(&mut worker, &|| trace().matches("start ").count() == 2);
    assert_eq!(team.now(), reset);
    physics.lock().mode = SimulationMode::Running;
    wait(&mut worker, &|| team.now() > reset);
    drop(worker);
    runtime.block_on(async { driver.session.lock().await.stop().await.unwrap() });
    let text = trace();
    assert!(
        text.contains(&format!("{} 3 2\n", paused.as_nanos())),
        "{text}"
    );
    assert!(
        text.contains(&format!("{} 0 0\n", reset.as_nanos())),
        "{text}"
    );
    assert_eq!(text.matches("stop").count(), 2);
}

/// Check every observation from t=3 to t=63, inclusive. No observations are
/// sent back to the client other than its ordinary body sensors.
#[test]
#[ignore = "set K1_STAND_CLIENT and K1_STAND_CWD to an external stand fixture"]
fn unaided_stand() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let config = configuration();
    let driver = runtime.block_on(ExternalDriver::start(
        &config,
        Path::new(&std::env::var("K1_STAND_CLIENT")?),
        Path::new(&std::env::var("K1_STAND_CWD")?),
        None,
    ))?;
    #[derive(Debug, Default)]
    struct Standing {
        samples: usize,
        origin: Option<nalgebra::Vector2<f32>>,
        min_height: f32,
        max_tilt_deg: f32,
        max_drift: f32,
    }
    let metrics = Arc::new(Mutex::new(Standing {
        min_height: f32::INFINITY,
        ..Default::default()
    }));
    let observed = metrics.clone();
    driver.observe(move |time, body, control| {
        if time < Time::from_nanos(3_000_000_000) {
            return Ok(());
        }
        let mut stats = observed.lock().unwrap();
        let pose = &body.robot_to_world;
        let height = pose.translation.z;
        let xy = pose.translation.vector.xy();
        let drift = (xy - *stats.origin.get_or_insert(xy)).norm();
        let tilt = (pose.rotation * nalgebra::Vector3::z())
            .angle(&nalgebra::Vector3::z())
            .to_degrees();
        if !(height >= 0.45
            && tilt <= 20.0
            && drift <= 0.20
            && body.support.is_some()
            && control.supports_standing())
        {
            return Err(format!(
                "stand failed at {time:?}: height={height}, tilt={tilt}, drift={drift}, support={:?}, active legs={}",
                body.support,
                control.supports_standing()
            ));
        }
        stats.samples += 1;
        stats.min_height = stats.min_height.min(height);
        stats.max_tilt_deg = stats.max_tilt_deg.max(tilt);
        stats.max_drift = stats.max_drift.max(drift);
        Ok(())
    });
    run_motion(&runtime, config, driver, Duration::from_millis(63_002))?;
    let stats = metrics.lock().unwrap();
    println!("{stats:?}");
    assert_eq!(stats.samples, 30001);
    Ok(())
}

#[test]
#[ignore = "requires Python bindings, see external/README.md"]
fn debugger_timeout_only_extends_sensor_replies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("action"), "debugger")?;
    run_external(
        configuration(),
        Duration::from_millis(4),
        &client("probe.py"),
        dir.path(),
        Some(Duration::from_secs(3)),
    )
}

#[test]
#[ignore = "requires Python bindings, see external/README.md"]
fn reset_reaps_slow_exit_but_final_stop_is_strict() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("action"), "hang_exit")?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let driver =
            ExternalDriver::start(&configuration(), &client("probe.py"), dir.path(), None).await?;
        driver.restart().await?;
        let error = driver.session.lock().await.stop().await.unwrap_err();
        assert!(format!("{error:#}").contains("client did not exit"));
        let trace = fs::read_to_string(dir.path().join("trace"))?;
        assert_eq!(trace.matches("start ").count(), 2);
        assert_eq!(trace.matches("stop").count(), 2);
        #[cfg(target_os = "linux")]
        for pid in trace.lines().filter_map(|line| line.strip_prefix("start ")) {
            assert!(
                !Path::new("/proc").join(pid).exists(),
                "client {pid} leaked"
            );
        }
        Ok(())
    })
}

#[tokio::test]
async fn external_controller_swaps_the_world_frame_with_the_delivered_packet() {
    use crate::{
        RefereeMode, TeamId,
        network::{Network, tests::state_packet},
    };
    let network = Network::new(0, 0).await.unwrap();
    let endpoint = network.add_external(RobotId::FIRST).await.unwrap();
    let clock = ros_z::time::Clock::logical(Time::zero());
    let game = matches::Match::new(
        TeamId::Hulks,
        RefereeMode::External,
        endpoint.clone(),
        clock.clone(),
    );
    let home = state_packet();
    let mut away = home.clone();
    away[12] = 0;
    away.swap(18, 88);
    for packet in [&home, &away, &[0; 158][..]] {
        endpoint.inbox.lock().unwrap().state.push(packet);
    }
    assert!(!game.away.load(Relaxed));
    assert_eq!(
        game.input().game_controller,
        [home.clone(), away.clone(), vec![0; 158]]
    );
    assert!(game.away.load(Relaxed));
    assert!(game.input().game_controller.is_empty());
    assert!(game.away.load(Relaxed));
    let mut invalid = home.clone();
    invalid[12] = 255; // Invalid firstHalf despite a valid header and team order.
    endpoint.inbox.lock().unwrap().state.push(&invalid);
    assert_eq!(game.input().game_controller, [invalid]);
    assert!(game.away.load(Relaxed));
    endpoint.inbox.lock().unwrap().state.push(&home);
    game.input();
    assert!(!game.away.load(Relaxed));

    // An old packet must never undo a side change from the built-in referee.
    let automatic = matches::Match::new(
        TeamId::Hulks,
        RefereeMode::Automatic,
        endpoint.clone(),
        clock,
    );
    automatic.reset(true);
    endpoint.inbox.lock().unwrap().state.push(&home);
    automatic.input();
    assert!(automatic.away.load(Relaxed));
}

#[test]
fn world_rotation_preserves_identity_height_and_relative_geometry() {
    use crate::observations::WorldPlayer;
    use nalgebra::{UnitQuaternion, Vector2};
    let me = RobotId::FIRST;
    let other = RobotId {
        team: crate::TeamId::Opponents,
        number: 1,
    };
    let mut frame = crate::observations::WorldSnapshot {
        ball: None,
        players: vec![
            WorldPlayer {
                id: me,
                ground_position: Vector2::new(-2., 3.),
                trunk_rotation: UnitQuaternion::from_euler_angles(0., 0., 0.4),
            },
            WorldPlayer {
                id: other,
                ground_position: Vector2::new(1., -2.),
                trunk_rotation: UnitQuaternion::from_euler_angles(1.5, 0., 0.),
            },
        ],
    };
    let home = matches::world(&frame, me, false);
    assert!(home.ball.is_none());
    assert_eq!(home.others.len(), 1);
    assert!(!home.others[0].upright);
    assert_eq!(home.others[0].team, 5);
    frame.ball = Some(crate::observations::Ball {
        id: 12,
        position: [1., 2., 3.],
        velocity: [-1., 2., -3.],
    });
    let away = matches::world(&frame, me, true);
    let pose = away.self_pose.unwrap();
    assert_eq!((pose.x, pose.y), (2., -3.));
    assert!((pose.yaw - home.self_pose.unwrap().yaw + std::f32::consts::PI).abs() < 0.00001);
    let ball = away.ball.unwrap();
    let p = ball.position.unwrap();
    let v = ball.velocity.unwrap();
    assert_eq!((p.x, p.y, p.z), (-1., -2., 3.));
    assert_eq!((v.x, v.y, v.z), (1., -2., -3.));
    let reversed = matches::world(&frame, other, true);
    assert!(reversed.others[0].upright);
    assert_eq!(reversed.others[0].team, 24);
    assert_eq!(reversed.others[0].pose, Some(pose));
}
