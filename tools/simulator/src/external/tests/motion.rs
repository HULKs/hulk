//! Test only the physical result here. The external fixture checks its own
//! motion phases without sending team-specific status over the protocol.
use super::*;
use crate::{robot_io::JOINTS, simulation::Speed};
use booster::RobotMode;
use nalgebra::{Isometry3, Vector3};
use types::support_foot::SupportFootState;

const STEP_MS: usize = (protocol::STEP_NS / 1_000_000) as usize;
const TRIAL_MS: usize = 25_000;
const PAUSE_MS: usize = 5000;

struct Sample {
    pose: Isometry3<f32>,
    support: Option<SupportFootState>,
    active_legs: bool,
    positions: [f32; JOINTS.len()],
}

fn check_motion(samples: &[Sample]) {
    assert_eq!(samples.len(), TRIAL_MS / STEP_MS);
    let at = |ms| &samples[ms / STEP_MS];
    let start = at(3000).pose;
    let forward = |ms| (start.inverse() * at(ms).pose).translation.x;
    let travel = forward(7000);
    println!(
        "Walked {travel:.3} m, {:.3} m before pause",
        forward(PAUSE_MS)
    );
    assert!(forward(PAUSE_MS) > 0.5 && travel - forward(PAUSE_MS) > 0.5);
    let walk = &samples[3000 / STEP_MS..7000 / STEP_MS];
    for side in [SupportFootState::Left, SupportFootState::Right] {
        assert!(
            walk.iter().any(|s| s.support == Some(side)),
            "no {side:?} support"
        );
    }
    for (i, sample) in samples.iter().enumerate() {
        let ms = i * STEP_MS;
        let height = sample.pose.translation.z;
        let rotation = sample.pose.rotation;
        if matches!(ms, 2000..9000 | 15000..17000 | 23000..) {
            let tilt = (rotation * Vector3::z()).angle(&Vector3::z()).to_degrees();
            assert!(
                height >= 0.45 && tilt <= 20.,
                "at {ms} ms: height {height}, tilt {tilt}"
            );
            if !matches!(ms, 3000..8750) {
                assert!(
                    sample.support.is_some() && sample.active_legs,
                    "unsupported at {ms} ms"
                );
            }
        }
        // Face down, then face up. Require sustained low poses before recovery.
        if matches!(ms, 10000..11000 | 18000..19000) {
            let facing_z = (rotation * Vector3::x()).z;
            let direction = if ms < 17000 { -1. } else { 1. };
            assert!(
                height < 0.18 && facing_z * direction > 0.85,
                "expected fall at {ms} ms: height {height}, facing z {facing_z}"
            );
        }
    }
}

#[test]
#[ignore = "requires K1_MOTION_CLIENT and K1_MOTION_CWD, see external/bhuman/README.md"]
fn native_motion() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let config = configuration();
    let driver = runtime.block_on(ExternalDriver::start(
        &config,
        Path::new(&std::env::var("K1_MOTION_CLIENT")?),
        Path::new(&std::env::var("K1_MOTION_CWD")?),
        None,
    ))?;
    let team = Team::motion_test(runtime.handle().clone(), config, driver.clone());
    let (_app, physics) = headless::scene(&team, false);
    let robot = team.members()[0].entity.unwrap();
    let joint = format!("object_{}_world_joint", robot.to_bits());
    let edits = physics.clone();
    let trace = Arc::new(Mutex::new(Vec::new()));
    let recorded = trace.clone();
    driver.observe(move |time, body, control| {
        let mut samples = recorded.lock().unwrap();
        let ms = samples.len() * STEP_MS;
        if time != Time::from_nanos(ms as i64 * 1_000_000) {
            return Err(format!("expected sample at {ms} ms, got {time:?}"));
        }
        let elapsed = ms % TRIAL_MS;
        let mode = if elapsed == 0 {
            RobotMode::Damping
        } else {
            RobotMode::Custom
        };
        if control.mode != mode || control.command.is_some() != (mode == RobotMode::Custom) {
            return Err(format!(
                "expected {mode:?} at {ms} ms, got {:?}",
                control.mode
            ));
        }
        samples.push(Sample {
            pose: body.robot_to_world,
            support: body.support,
            active_legs: control.supports_standing(),
            positions: std::array::from_fn(|i| body.low_state.motor_state_serial[i].position),
        });
        // Edits queued inside begin_step run before the next tick, at either speed.
        let next = elapsed + STEP_MS;
        if next == PAUSE_MS || next == TRIAL_MS {
            edits.set_mode(SimulationMode::Paused);
        }
        if next == 9000 || next == 17000 {
            let joint = joint.clone();
            edits.edit(move |world| {
                let data = world.data_mut();
                let mut root = data
                    .joint(&joint)
                    .ok_or("missing robot free joint")?
                    .view_mut(data);
                // One velocity impulse along world Y (initial forward), in m/s.
                root.qvel[1] += if next == 9000 { 3.5 } else { -2.5 };
                Ok(())
            });
        }
        Ok(())
    });
    physics.lock().mode = SimulationMode::Paused;
    let mut worker = PhysicsWorker::start_team(physics.clone(), team.clone());
    let wait = |worker: &mut PhysicsWorker, condition: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !condition() {
            assert_eq!(worker.poll(), None);
            assert!(Instant::now() < deadline, "stalled at {:?}", team.now());
            thread::sleep(Duration::from_millis(5));
        }
    };
    for (i, speed) in [Speed::Normal, Speed::Quadruple].into_iter().enumerate() {
        worker.set_speed(speed);
        if i > 0 {
            worker.reset_robot(RobotId::FIRST);
            wait(&mut worker, &|| {
                driver.control.borrow().mode == RobotMode::Damping
            });
        }
        let started = Instant::now();
        for end in [PAUSE_MS, TRIAL_MS] {
            physics.lock().mode = SimulationMode::Running;
            wait(&mut worker, &|| {
                physics.lock().mode == SimulationMode::Paused
            });
            let ms = i * TRIAL_MS + end;
            thread::sleep(Duration::from_millis(50));
            assert_eq!(team.now(), Time::from_nanos(ms as i64 * 1_000_000));
            assert_eq!(trace.lock().unwrap().len(), ms / STEP_MS);
        }
        println!(
            "{} playback, {:?} wall time",
            speed.label(),
            started.elapsed()
        );
        check_motion(&trace.lock().unwrap()[i * TRIAL_MS / STEP_MS..]);
    }
    drop(worker);
    runtime.block_on(async { driver.session.lock().await.stop().await })?;

    let samples = trace.lock().unwrap();
    let (first, replay) = samples.split_at(TRIAL_MS / STEP_MS);
    let mut max_error = 0_f32;
    for (i, (a, b)) in first.iter().zip(replay).enumerate() {
        for (j, name) in JOINTS.iter().enumerate() {
            let error = (a.positions[j] - b.positions[j]).abs();
            assert!(
                error <= 0.001,
                "{name} differs by {error} rad at {} ms",
                i * STEP_MS
            );
            max_error = max_error.max(error);
        }
    }
    println!(
        "{} samples per run, max joint difference {max_error} rad",
        first.len()
    );
    Ok(())
}

/// Generic 50 Hz K1 policy trial. Velocity requests belong to the client.
/// Check independent body measurements and the 500 Hz command stream here.
#[test]
#[ignore = "set K1_WALK_CLIENT and K1_WALK_CWD to an external walking fixture"]
fn walk_and_stop() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let config = configuration();
    let driver = runtime.block_on(ExternalDriver::start(
        &config,
        Path::new(&std::env::var("K1_WALK_CLIENT")?),
        Path::new(&std::env::var("K1_WALK_CWD")?),
        None,
    ))?;
    struct WalkSample {
        pose: Isometry3<f32>,
        support: Option<SupportFootState>,
        targets: Option<[f32; JOINTS.len()]>,
    }
    const HZ: usize = 1000 / STEP_MS;
    let trace = Arc::new(Mutex::new(Vec::<WalkSample>::with_capacity(8 * HZ)));
    let recorded = trace.clone();
    driver.observe(move |time, body, control| {
        let mut samples = recorded.lock().unwrap();
        let tick = samples.len();
        if time.as_nanos() != (tick as u64 * protocol::STEP_NS) as i64 {
            return Err(format!("unexpected time at tick {tick}"));
        }
        if tick == 0 {
            if control.mode != RobotMode::Damping {
                return Err("expected Damping".into());
            }
        } else if !control.supports_standing() {
            return Err(format!("expected active Custom legs at {time:?}"));
        }
        samples.push(WalkSample {
            pose: body.robot_to_world,
            support: body.support,
            targets: control
                .command
                .as_ref()
                .map(|cmd| std::array::from_fn(|i| cmd.motor_commands[i].position)),
        });
        Ok(())
    });
    run_motion(&runtime, config, driver, Duration::from_secs(8))?;
    let samples = trace.lock().unwrap();
    assert_eq!(samples.len(), 8 * HZ);
    // Each reply takes effect one tick later. The final target is still
    // active when the trial ends, so the last chunk is one tick shorter.
    for block in samples[1..].chunks(HZ / 50) {
        assert!(
            block.iter().all(|s| s.targets == block[0].targets),
            "target changed between 50 Hz updates"
        );
    }
    let mut min_height = f32::INFINITY;
    let mut max_tilt = 0f32;
    for (tick, sample) in samples.iter().enumerate() {
        let tilt = (sample.pose.rotation * Vector3::z())
            .angle(&Vector3::z())
            .to_degrees();
        let height = sample.pose.translation.z;
        assert!(
            height >= 0.45 && tilt <= 25.,
            "tick {tick}: height {height}, tilt {tilt}"
        );
        min_height = min_height.min(height);
        max_tilt = max_tilt.max(tilt);
    }
    let travel = (samples[2 * HZ].pose.inverse() * samples[6 * HZ].pose).translation;
    let settled = &samples[7 * HZ..];
    let drift = settled
        .iter()
        .map(|s| {
            (s.pose.translation.vector - settled[0].pose.translation.vector)
                .xy()
                .norm()
        })
        .fold(0f32, f32::max);
    println!(
        "{} samples, forward {:.3} m, lateral {:.3} m, final drift {drift:.3} m, min height {min_height:.3} m, max tilt {max_tilt:.2} deg",
        samples.len(),
        travel.x,
        travel.y
    );
    assert!(travel.x > 1.0 && travel.y.abs() < 0.5);
    assert!(drift < 0.1 && settled.iter().all(|s| s.support.is_some()));
    for foot in [SupportFootState::Left, SupportFootState::Right] {
        assert!(
            samples[2 * HZ..6 * HZ]
                .iter()
                .any(|s| s.support == Some(foot))
        );
    }
    Ok(())
}
