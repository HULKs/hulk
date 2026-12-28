use super::*;
use crate::team_selection::{PlayerOptions, TeamChoice, TeamSelection};
use game_controller_core::types::{SetPlay, Side};

#[test]
#[ignore = "requires K1_SOCCER_CLIENT and K1_SOCCER_CWD"]
fn perfect_world() {
    trial(TeamChoice::Bhuman, true);
}

#[test]
#[ignore = "requires K1_SOCCER_CLIENT and K1_SOCCER_CWD"]
fn detections() {
    trial(TeamChoice::Bhuman, false);
}

#[test]
#[ignore = "requires K1_ROBOEIREANN_CLIENT and K1_ROBOEIREANN_CWD"]
fn roboeireann_detections() {
    trial(TeamChoice::RoboEireann, false);
}

fn trial(home: TeamChoice, world: bool) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut config = small_field();
    config.robot_count = 3;
    let team = soccer_team(&rt, config, home, world).unwrap();
    let referee = team.referee().unwrap();
    let mut drivers = Vec::new();
    for member in team.members() {
        let driver = member.into_external();
        assert_eq!(driver.setup.players_per_team, 3);
        let game = driver.game.as_ref().unwrap();
        assert_eq!(
            game.subscription().world_every_n_steps,
            if world { 10 } else { 0 }
        );
        assert_eq!(
            game.subscription().camera_every_n_steps,
            if world { 0 } else { 10 }
        );
        drivers.push(driver);
    }
    referee
        .engine
        .lock()
        .unwrap()
        .core
        .params
        .competition
        .set_plays[SetPlay::KickOff]
        .ready_duration = Duration::from_secs(15);
    let (_app, physics) = headless::scene(&team, true);
    physics.lock().mode = SimulationMode::Running;
    let mut worker = PhysicsWorker::start_team(physics, team.clone());
    worker.set_speed(crate::simulation::Speed::Sixteenfold);
    let end = team.now() + Duration::from_secs(90);
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(120));
        if let Some(e) = worker.poll() {
            panic!("{e}");
        }
        if team.now() >= end
            || referee.engine.lock().unwrap().core.get_game(false).teams[Side::Home].score > 0
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    drop(worker);
    team.stop_external(false).unwrap();
    let e = referee.engine.lock().unwrap();
    for event in &e.events {
        eprintln!("{:?} {}", event.time, event.text);
    }
    assert_eq!(e.control_packet(0)[6], 3);
    assert!(e.core.get_game(false).teams[Side::Home].score > 0);
    let mut ball_errors = Vec::new();
    for driver in drivers {
        let reports = driver.game.as_ref().unwrap().reports.lock().unwrap();
        let mut errors = Vec::new();
        let mut seen = false;
        for report in reports.iter().skip(1) {
            let [x, y] = report.sample.ground;
            let status = &report.status;
            // GameControllerDataProvider sends the previous cognition frame's
            // BallModel. Match fresh sightings to that 50 Hz sample.
            if let Some(ball) = report.sample.previous_ball
                && ball.norm() < 1.2
                && status.ball_age == 0.020
            {
                ball_errors.push((ball - nalgebra::Vector2::from(status.ball) * 0.001).norm());
            }
            errors.push((x - status.pose[0] * 0.001).hypot(y - status.pose[1] * 0.001));
            seen |= (0.0..0.25).contains(&status.ball_age);
        }
        let id = driver.id;
        // RoboÉireann's keeper stays behind two players on the centre line
        // and can have the ball occluded for the entire attack.
        if home != TeamChoice::RoboEireann || id.number != 1 {
            assert!(seen, "{id} reported no recent ball sighting");
        }
        assert!(errors.len() >= 15, "{id} returned too few poses");
        errors.sort_by(f32::total_cmp);
        let p90 = errors[(errors.len() * 9).div_ceil(10) - 1];
        eprintln!(
            "{id} {} reports, position p90 {p90:.3} m, worst {:.3} m",
            errors.len(),
            errors.last().unwrap()
        );
        assert!(p90 < if world { 0.10 } else { 0.50 });
    }
    assert!(ball_errors.len() >= 10, "too few close-range ball reports");
    ball_errors.sort_by(f32::total_cmp);
    let median = ball_errors[ball_errors.len() / 2];
    let worst = *ball_errors.last().unwrap();
    eprintln!(
        "{} close ball reports, median {median:.4} m, worst {worst:.4} m",
        ball_errors.len()
    );
    if world {
        assert!(worst < 0.001);
    } else {
        assert!(median < 0.020);
    }
}

fn surveyed_frame(yaw: f32, blocked: bool) -> wire::CameraFrame {
    surveyed_camera(yaw, 0., blocked)
}

fn surveyed_camera(yaw: f32, roll: f32, blocked: bool) -> wire::CameraFrame {
    surveyed_features(
        yaw,
        roll,
        blocked,
        false,
        CameraFeatures::All,
        &Default::default(),
        &mut camera::Scratch::default(),
    )
}

fn surveyed_features(
    yaw: f32,
    roll: f32,
    blocked: bool,
    fallen: bool,
    features: CameraFeatures,
    observations: &crate::observations::ObservationParameters,
    scratch: &mut camera::Scratch,
) -> wire::CameraFrame {
    use crate::{observations::Ball, observations::CameraScene, robot_io::RobotBinding};
    use mujoco_rs::prelude::{MjData, MjSpec, MjtGeomBase};
    use nalgebra::{Isometry3, Matrix3, UnitQuaternion};
    let mut spec =
        MjSpec::from_xml(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/k1_robot.xml")).unwrap();
    if blocked {
        spec.world_body_mut()
            .add_geom()
            .with_type(MjtGeomBase::mjGEOM_BOX)
            .with_size([0.1, 0.2, 0.7])
            .with_pos([2., 0., 0.7]);
    }
    let mut data = MjData::new(Arc::new(spec.compile().unwrap()));
    data.forward();
    let mut sample = RobotBinding::new(&data, "").unwrap().observe(&data);
    // A level camera one metre above the turf at (1, 0). Camera axes
    // are right, down, forward in a forward, left, up world.
    let rotation = UnitQuaternion::from_euler_angles(roll, 0., yaw)
        * UnitQuaternion::from_matrix(&Matrix3::new(0., 0., 1., -1., 0., 0., 0., -1., 0.));
    sample.camera_to_world = Isometry3::from_parts([1., 0., 1.].into(), rotation);
    let field = crate::FieldConfiguration::load(&configuration().paths, "hsl_small").unwrap();
    let ball = Ball {
        id: 1,
        position: [2.5, 0., 0.073],
        velocity: [0.; 3],
    };
    let mut other = sample.clone();
    other.robot_to_world = Isometry3::translation(4., 0.25, 0.5);
    if fallen {
        other.robot_to_world.rotation =
            UnitQuaternion::from_euler_angles(0., std::f32::consts::FRAC_PI_2, 0.);
    }
    other.ground_to_world = Isometry3::translation(4., 0., 0.);
    let target =
        crate::observations::RobotTarget::new(&other, hsl_network_messages::TeamColor::Green);
    let opponent = RobotId {
        team: crate::TeamId::Opponents,
        number: 1,
    };
    let scene = CameraScene {
        observations,
        viewer: RobotId::FIRST,
        data: &data,
        sample: &sample,
        field: &field,
        balls: &[ball],
        players: &[(opponent, target)],
    };
    let truth = crate::observations::native(scene.detections());
    let native = crate::observations::ObservationNoise::default().apply(&truth, observations);
    let image = camera::capture(scene, features, scratch);
    if features != CameraFeatures::MarkingsOnly {
        assert_eq!(native.len(), image.objects.len());
        for (measurement, object) in native.iter().zip(&image.objects) {
            let area = measurement.bounding_box.area;
            let (min, max) = (object.min.unwrap(), object.max.unwrap());
            assert_eq!(
                [area.min.x(), area.min.y(), area.max.x(), area.max.y()],
                [min.x, min.y, max.x, max.y]
            );
        }
    }
    image
}

#[test]
fn external_objects_share_native_noise_and_dropout() {
    // surveyed_features checks every returned box against the native measurements.
    let camera = |dropout| {
        surveyed_features(
            0.,
            0.,
            false,
            true,
            CameraFeatures::All,
            &crate::observations::ObservationParameters {
                seed: 42,
                pixel_noise_std_dev: 3.,
                detection_dropout_probability: dropout,
            },
            &mut camera::Scratch::default(),
        )
    };
    let noisy = camera(0.);
    assert_eq!(noisy, camera(0.));
    let robot = noisy
        .objects
        .iter()
        .find(|o| o.label() == wire::detection::Class::Robot)
        .unwrap();
    assert!(robot.fallen);
    assert_eq!(robot.jersey(), wire::detection::Jersey::Green);
    assert_ne!(
        (robot.min.unwrap().x + robot.max.unwrap().x) * 0.5,
        noisy.cx
    );
    let partial = camera(0.5);
    assert!(!partial.objects.is_empty());
    assert!(partial.objects.len() < noisy.objects.len());
    let lost = camera(1.);
    assert!(lost.objects.is_empty());
    assert_eq!(lost.markings, noisy.markings);
}

#[test]
fn robot_boxes_share_ground_anchor_pose_and_occlusion() {
    let mut heights = Vec::new();
    for fallen in [false, true] {
        for blocked in [false, true] {
            let image = surveyed_features(
                0.,
                0.,
                blocked,
                fallen,
                CameraFeatures::ObjectsOnly,
                &Default::default(),
                &mut camera::Scratch::default(),
            );
            let robot = image
                .objects
                .iter()
                .find(|o| o.label() == wire::detection::Class::Robot);
            assert_eq!(robot.is_none(), blocked);
            if let Some(robot) = robot {
                assert_eq!(robot.fallen, fallen);
                assert_eq!(robot.jersey(), wire::detection::Jersey::Green);
                let (min, max) = (robot.min.unwrap(), robot.max.unwrap());
                assert!(((min.x + max.x) * 0.5 - image.cx).abs() < 0.001);
                assert!((max.y - (image.cy + image.fy / 3.)).abs() < 0.001);
                heights.push(max.y - min.y);
            }
        }
    }
    assert!(heights[0] > heights[1]);
}

#[test]
fn camera_subscriptions_preserve_all_requested_pixels() {
    // Reuse a camera across model rebuilds, including a new occluder.
    let mut scratch = camera::Scratch::default();
    for blocked in [false, true] {
        let full = surveyed_frame(0., blocked);
        if !blocked {
            assert!(!full.markings.is_empty());
            assert!(!full.objects.is_empty());
        }
        let mut objects = full.clone();
        objects.markings.clear();
        assert_eq!(
            surveyed_features(
                0.,
                0.,
                blocked,
                false,
                CameraFeatures::ObjectsOnly,
                &Default::default(),
                &mut scratch
            ),
            objects
        );
        let mut markings = full;
        markings.objects.clear();
        assert_eq!(
            surveyed_features(
                0.,
                0.,
                blocked,
                false,
                CameraFeatures::MarkingsOnly,
                &Default::default(),
                &mut scratch
            ),
            markings
        );
    }
}

#[test]
fn rolled_camera_keeps_robot_boxes_ordered_and_anchored_at_the_feet() {
    let frame = surveyed_camera(0., std::f32::consts::PI, false);
    let robot = frame
        .objects
        .iter()
        .find(|d| d.label() == wire::detection::Class::Robot)
        .unwrap();
    let foot = robot.max.unwrap().y;
    assert!(robot.min.unwrap().y < foot);
    assert!((foot - (frame.cy - frame.fy / 3.)).abs() < 0.001);
}

#[test]
fn visibility_follows_head_and_occluders() {
    use wire::detection::Class;
    let front = surveyed_frame(0., false);
    let turned = surveyed_frame(0.3, false);
    let blocked = surveyed_frame(0., true);
    let find = |f: &wire::CameraFrame, c| {
        f.objects
            .iter()
            .find(|d| d.label() == c)
            .map(|d| d.min.unwrap().x)
    };
    for class in [Class::PenaltyMark, Class::Ball] {
        assert!(find(&turned, class).unwrap() > find(&front, class).unwrap());
        assert_eq!(find(&blocked, class), None);
    }
    assert!(find(&surveyed_frame(std::f32::consts::PI, false), Class::Ball).is_none());
    assert!(find(&blocked, Class::GoalPost).is_some());
    assert!(front.markings.iter().any(|m| {
        m.points
            .windows(2)
            .any(|p| p[0].x.min(p[1].x) <= front.cx && p[0].x.max(p[1].x) >= front.cx)
    }));
    assert!(
        blocked
            .markings
            .iter()
            .all(|m| m.points.iter().all(|p| p.x < blocked.cx)
                || m.points.iter().all(|p| p.x > blocked.cx))
    );
}

#[test]
#[ignore = "requires the packaged team projection fixtures"]
fn team_projections() {
    use prost::Message;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let frame = surveyed_frame(0., false).encode_to_vec();
    for client in [
        "K1_BHUMAN_PROJECTION",
        "K1_NUBOTS_PROJECTION",
        "K1_ROBOEIREANN_PROJECTION",
    ] {
        let mut child = Command::new(std::env::var_os(client).expect(client))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&frame).unwrap();
        assert!(child.wait().unwrap().success(), "{client} failed");
    }
}

// Exercise the launcher's real team defaults with the binaries under test.
fn soccer_team(
    rt: &tokio::runtime::Runtime,
    config: Configuration,
    home: TeamChoice,
    world: bool,
) -> Result<Team> {
    let teams = TeamSelection {
        home,
        away: TeamChoice::Nubots,
    };
    let roster = teams.roster(
        [config.robot_count, config.opponent_count],
        PlayerOptions {
            world,
            ..Default::default()
        },
        |team| {
            let (program, cwd) = match team {
                TeamChoice::Bhuman => ("K1_SOCCER_CLIENT", "K1_SOCCER_CWD"),
                TeamChoice::Nubots => ("K1_NUBOTS_CLIENT", "K1_NUBOTS_CWD"),
                TeamChoice::RoboEireann => ("K1_ROBOEIREANN_CLIENT", "K1_ROBOEIREANN_CWD"),
                TeamChoice::Hulks => unreachable!(),
            };
            Ok((std::env::var(program)?.into(), std::env::var(cwd)?.into()))
        },
    )?;
    Team::new(rt, config, roster)
}

/// Exercise native configuration loaders and localisation on every field.
/// Rotate through the six competitions and five ball settings independently.
#[test]
#[ignore = "requires B-Human and NUbots soccer clients"]
fn autonomous_match_locations() -> Result<()> {
    check_locations(TeamChoice::Bhuman)
}

#[test]
#[ignore = "requires RoboÉireann and NUbots soccer clients"]
fn autonomous_match_locations_roboeireann() -> Result<()> {
    check_locations(TeamChoice::RoboEireann)
}

fn check_locations(home: TeamChoice) -> Result<()> {
    use crate::{BallSize, Competition, Division, FieldConfiguration};
    let rt = tokio::runtime::Runtime::new()?;
    for (i, (location, field)) in FieldConfiguration::all().into_iter().enumerate() {
        let ball = BallSize::ALL[i % BallSize::ALL.len()];
        let competition = Competition {
            division: Division::ALL[i % Division::ALL.len()],
            advanced: i % 2 == 0,
        };
        let count = competition.players().min(crate::setup::MAX_PLAYERS);
        eprintln!("Testing {location} {ball:?} {competition:?} {count}v{count}");
        let config = Configuration {
            location,
            field: field.with_ball(ball),
            competition,
            referee: crate::RefereeMode::Automatic,
            robot_count: count,
            opponent_count: count,
            ..configuration()
        };
        let team = soccer_team(&rt, config, home, false)?;
        let (_app, physics) = headless::scene(&team, true);
        headless::run_for(physics, &team, Duration::from_secs(3))?;
        for member in team.members() {
            let driver = member.into_external();
            let game = driver.game.as_ref().unwrap();
            let reports = game.reports.lock().unwrap();
            // The GC pose is team relative, while the physics pose is absolute.
            let sign = if driver.away() { -1. } else { 1. };
            let best = reports
                .iter()
                .map(|report| {
                    let [x, y] = if driver.id.team == crate::TeamId::Hulks {
                        report.sample.ground
                    } else {
                        report.sample.trunk
                    };
                    let status = &report.status;
                    (sign * x - status.pose[0] * 0.001).hypot(sign * y - status.pose[1] * 0.001)
                })
                .fold(f32::INFINITY, f32::min);
            ensure!(
                best < 0.3,
                "{} walk-in error {best} m in {} reports",
                driver.id,
                reports.len()
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires B-Human and NUbots soccer clients"]
fn autonomous_match() {
    play_halves(TeamChoice::Bhuman);
}

#[test]
#[ignore = "requires RoboÉireann and NUbots soccer clients"]
fn autonomous_match_roboeireann() {
    play_halves(TeamChoice::RoboEireann);
}

fn play_halves(home: TeamChoice) {
    use crate::simulation::Speed;
    use game_controller_core::types::{Phase, State};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut config = small_field();
    config.robot_count = 3;
    config.opponent_count = 3;
    let team = soccer_team(&rt, config, home, false).unwrap();
    let referee = team.referee().unwrap();
    let half = Duration::from_secs(60);
    referee.engine.lock().unwrap().set_test_timing(half);
    let drivers: Vec<_> = team
        .members()
        .into_iter()
        .map(crate::team::Member::into_external)
        .collect();
    let (_app, physics) = headless::scene(&team, true);
    physics.lock().mode = SimulationMode::Running;
    let mut worker = PhysicsWorker::start_team(physics, team.clone());
    worker.set_speed(Speed::Sixteenfold);
    let start = Instant::now();
    let mut last = None;
    let mut played = [false; 2];
    let mut reports = [0; 6];
    loop {
        assert!(start.elapsed() < Duration::from_secs(600), "match stalled");
        if let Some(e) = worker.poll() {
            panic!("{e}");
        }
        {
            let engine = referee.engine.lock().unwrap();
            let game = engine.core.get_game(false);
            if last != Some((game.phase, game.state)) {
                eprintln!(
                    "MATCH {:?} {:?} {:?} {} {} NUbots {}",
                    engine.core.get_time(),
                    game.phase,
                    game.state,
                    home.name(),
                    game.teams[Side::Home].score,
                    game.teams[Side::Away].score
                );
                last = Some((game.phase, game.state));
                let second = game.phase == Phase::SecondHalf;
                if game.state == State::Playing {
                    played[usize::from(second)] = true;
                }
                if game.state == State::Finished {
                    for (n, d) in drivers.iter().enumerate() {
                        let id = d.id;
                        let g = d.game.as_ref().unwrap();
                        assert!(!d.setup.world_available);
                        assert_eq!(g.subscription().world_every_n_steps, 0);
                        assert_eq!(g.subscription().camera_every_n_steps, 10);
                        assert_eq!(d.away(), id.team.default_away() != second);
                        let data = g.reports.lock().unwrap();
                        let samples = &data[reports[n]..];
                        let sightings = samples
                            .iter()
                            .filter(|r| (0.0..0.5).contains(&r.status.ball_age))
                            .count();
                        eprintln!(
                            "{id} {} returns, {sightings} recent ball sightings",
                            samples.len()
                        );
                        assert!(samples.len() > 10, "{id} stopped reporting");
                        assert!(sightings > 0, "{id} never reported seeing the ball");
                        reports[n] = data.len();
                    }
                    if second {
                        break;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    drop(worker);
    team.stop_external(false).unwrap();
    for event in &referee.engine.lock().unwrap().events {
        eprintln!("EVENT {:?} {}", event.time, event.text);
        assert!(!event.text.contains("HULKs") && !event.text.contains("Opponents"));
    }
    assert_eq!(played, [true, true]);
}

/// Check the real camera mount and leg odometry during the walk-in. The
/// surveyed projection test uses a known camera pose and bypasses both.
#[test]
#[ignore = "requires K1_NUBOTS_CLIENT and K1_NUBOTS_CWD"]
fn nubots_goalkeeper() -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    let team = soccer_team(&rt, small_field(), TeamChoice::Nubots, false)?;
    let (_app, physics) = headless::scene(&team, true);
    let member = team.members().into_iter().next().unwrap();
    let entity = member.entity.unwrap();
    let driver = member.into_external();
    let game = driver.game.as_ref().unwrap();
    assert_eq!(game.subscription().world_every_n_steps, 0);
    assert_eq!(game.subscription().camera_every_n_steps, 10);

    // Disturb only the physics state. All actuation stays with NUClear.
    let fall = std::env::var("K1_FALL").ok();
    let fallen = Arc::new(AtomicBool::new(false));
    if let Some(case) = &fall {
        let push = match case.as_str() {
            "forward" => Some(3.0),
            "backward" => Some(-1.9),
            "side" => None,
            _ => color_eyre::eyre::bail!("K1_FALL must be forward, backward or side"),
        };
        let prefix = format!("object_{}_", entity.to_bits());
        let edits = physics.clone();
        let observed = fallen.clone();
        let weak = Arc::downgrade(&driver);
        let at = team.now() + Duration::from_secs(8);
        driver.observe(move |time, body, _| {
            let pose = body.robot_to_world;
            if time == at {
                let forward = pose.rotation * nalgebra::Vector3::x();
                let prefix = prefix.clone();
                edits.edit(move |world| {
                    let data = world.data_mut();
                    let mut root = data.joint(&format!("{prefix}world_joint"))
                        .ok_or("missing robot free joint")?.view_mut(data);
                    if let Some(speed) = push {
                        root.qvel[0] += f64::from(forward.x) * speed;
                        root.qvel[1] += f64::from(forward.y) * speed;
                    } else {
                        // Side fall from NUbots 3 at 75 s in the recorded match.
                        // Restore height, quaternion (wxyz) and serial angles at
                        // rest, keeping the goalkeeper's own field position.
                        root.qpos[2..].copy_from_slice(&[0.18024406,0.29581174,0.75583595,-0.18598470,-0.55373019]);
                        root.qvel.fill(0.);
                        #[rustfmt::skip]
                        let angles: [f64;22] = [
                            -0.77608523, 0.38641609,
                            1.27669520, -1.74043079, -2.29598053, 0.03159281,
                            -0.41929019, 1.71059638, -2.30586039, -0.04091048,
                            -1.50640532, 0.40115649, 1.01306402, 1.86623687, -0.87400925, -0.35035379,
                            -0.81729276, 0.40323999, 1.00311220, -0.00313858, 0.34864916, -0.34904193,
                        ];
                        for (name,q) in crate::robot_io::JOINTS.into_iter().zip(angles) {
                            let mut joint=data.joint(&format!("{prefix}{name}")).ok_or("missing K1 joint")?.view_mut(data);
                            joint.qpos[0]=q;
                            joint.qvel[0]=0.;
                        }
                    }
                    Ok(())
                });
            }
            if weak.upgrade().unwrap().penalized() {
                return Err("penalty invalidated recovery trial".into());
            }
            let up = (pose.rotation * nalgebra::Vector3::z()).z;
            if time > at && pose.translation.z < 0.35 && up < 0.6 {
                observed.store(true, Relaxed);
            }
            if time >= at + Duration::from_secs(9) && (pose.translation.z < 0.45 || up < 0.94) {
                return Err(format!("not upright after recovery: height {:.3} m, up.z {up:.3}",pose.translation.z));
            }
            Ok(())
        });
    }
    let duration = Duration::from_secs(if fall.is_some() { 18 } else { 8 });
    headless::run_for(physics, &team, duration)?;
    ensure!(fall.is_none() || fallen.load(Relaxed), "no fall observed");
    let reports = game.reports.lock().unwrap();
    ensure!(reports.len() >= 15);
    let mut errors: Vec<_> = reports
        .iter()
        .take(15)
        .map(|r| {
            let [x, y] = r.sample.trunk;
            (x - r.status.pose[0] * 0.001).hypot(y - r.status.pose[1] * 0.001)
        })
        .collect();
    errors.sort_by(f32::total_cmp);
    eprintln!(
        "NUbots walk-in p90 {:.3} m, worst {:.3} m",
        errors[13], errors[14]
    );
    ensure!(errors[13] < 0.10, "walk-in position error above 10 cm");
    Ok(())
}
