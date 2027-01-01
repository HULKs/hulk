//! Single K1 rollouts with the simulator's measurement and serial PD path.
use std::{
    collections::HashMap,
    env, fs,
    io::{self, Write},
    path::Path,
    sync::Arc,
};

use booster::{JointsMotorState, LowCommand, MotorCommand};
use color_eyre::eyre::{Result, ensure};
use kinematics::joints::Joints;
use linear_algebra::{Orientation2, point, vector};
use motion_inference::{
    config::{Parameters, Policy},
    inference::{GetUpCommand, Inference, InferenceCommand, KickCommand, WalkCommand},
    locomotion::{KickRequest, leg},
    observation::{SensorFrame, VelocityEstimator},
};
use mujoco_rs::prelude::{MjSpec, MjtGeomBase, MjtObjBase};
use rand::{Rng, SeedableRng, rngs::StdRng};
use ros_z::time::Time;
use serde::Deserialize;
use serde_json::json;
use types::{
    joint_limits::JointLimits, motor_command::MotorCommand as Target,
    walking_velocity_limits::WalkingVelocityLimits,
};

use simulator_physics::{
    Data, JOINTS, Observation, RobotBinding,
    ball::{BallParameters, add_ball},
};

#[derive(Deserialize)]
struct Limits {
    joint_limits: JointLimits,
    walking_velocity_limits: WalkingVelocityLimits,
}

fn world(radius: f64, friction: f64, stops: &HashMap<String, [f64; 2]>) -> Result<Data> {
    #[derive(Deserialize)]
    struct Settings {
        ball: BallParameters,
    }
    let Settings { ball } = json5::from_str(&fs::read_to_string(
        "tools/simulator/parameters/simulator.json5",
    )?)?;
    let mut spec = MjSpec::from_xml("tools/simulator/assets/k1_robot.xml")?;
    ball.validate().map_err(color_eyre::eyre::Error::msg)?;
    // Begin slowing before the visual stop, allowing for soft constraint travel.
    for name in JOINTS {
        let joint = spec.joint_mut(name).expect("K1 joint");
        let [lo, hi] = *joint.range();
        let [min, max] = stops[name];
        joint
            .with_range([lo.max(min), hi.min(max)])
            .with_margin(0.01);
    }
    // The match model omits torso contacts. Only the floor needs to see these hulls.
    for link in [
        "Trunk",
        "Left_Hip_Yaw",
        "Right_Hip_Yaw",
        "Left_Shank",
        "Right_Shank",
    ] {
        spec.body_mut(link)
            .expect("K1 body")
            .add_geom()
            .with_type(MjtGeomBase::mjGEOM_MESH)
            .with_meshname(link)
            .with_contype(2)
            .with_conaffinity(0);
    }
    let world = spec.world_body_mut();
    world
        .add_geom()
        .with_type(MjtGeomBase::mjGEOM_PLANE)
        .with_conaffinity(1 | 2)
        .with_friction([friction, 0.005, 0.0001])
        .with_size([0., 0., 0.01])
        .with_solref([0.02, 1.]);
    add_ball(&mut spec, radius, &ball, 1).map_err(color_eyre::eyre::Error::msg)?;
    let data = Data::new(Box::new(spec.compile()?));
    ensure!(
        data.model_opt().timestep == 0.002 && data.qpos().len() == 36,
        "unexpected K1 model"
    );
    for (index, name) in JOINTS.iter().enumerate() {
        ensure!(
            data.model().name_to_id(MjtObjBase::mjOBJ_JOINT, name) == Some(index + 1),
            "joint order changed"
        );
    }
    Ok(data)
}

// Lay out the floating base, serial joints and free ball in MuJoCo order.
const BALL_Q: std::ops::Range<usize> = 29..32;
const BALL_V: std::ops::Range<usize> = 28..31;
const SETTLE: usize = 300; // 600 ms at 500 Hz
const POLICY_PERIOD: usize = 10; // 50 Hz

#[derive(Deserialize)]
struct Arms {
    shoulder_pitch_scale: f32,
    shoulder_roll_degrees: f32,
    shoulder_roll_scale: f32,
    knee_lateral_offset: f32,
    elbow_degrees: f32,
    elbow_scale: f32,
    kp: f32,
    kd: f32,
}

impl Arms {
    // The policy predicts legs only. Compose the walking arms from the
    // requested sole and knee positions as in the robot's motion node.
    fn swing(&self, joints: &mut Joints<Target>) {
        for (left, arm, angles) in [
            (true, &mut joints.left_arm, &joints.left_leg),
            (false, &mut joints.right_arm, &joints.right_leg),
        ] {
            let (sole, knee) = leg(&angles.map_ref(|m| m.position), left);
            let sign = if left { 1. } else { -1. };
            let pitch = sole.x() * self.shoulder_pitch_scale;
            let lateral = (sign * knee.y() - self.knee_lateral_offset).max(0.);
            let target = |position| Target {
                position,
                kp: self.kp,
                kd: self.kd,
                ..Target::zeros()
            };
            arm.shoulder_pitch = target(pitch);
            arm.shoulder_roll = target(
                sign * (self.shoulder_roll_degrees.to_radians()
                    + lateral * self.shoulder_roll_scale),
            );
            arm.shoulder_yaw = target(0.);
            arm.elbow = target(sign * (self.elbow_degrees.to_radians() + pitch * self.elbow_scale));
        }
    }
}

#[derive(Clone, Copy)]
struct Push {
    walk: WalkCommand,
    start: usize,
    duration: usize,
    recover: usize,
    force: [f64; 2],
    damping: f32,
}

#[derive(Clone, Copy)]
enum Action {
    Walk(WalkCommand),
    Kick { soft: bool, xy: [f64; 2] },
    Fall(Push),
}

impl Action {
    fn request(self, data: &Data, obs: &Observation, tick: usize) -> InferenceCommand {
        if tick < SETTLE {
            return InferenceCommand::Walk(WalkCommand::stand());
        }
        match self {
            Self::Walk(cmd) if tick < 1500 => InferenceCommand::Walk(cmd),
            Self::Walk(_) => InferenceCommand::Walk(WalkCommand::stand()),
            Self::Fall(push) if tick < push.start => InferenceCommand::Walk(push.walk),
            Self::Fall(_) => InferenceCommand::GetUp(GetUpCommand {}),
            Self::Kick { soft, .. } => {
                let frame = obs.ground_to_world.inverse();
                let p = frame * nalgebra::Point3::from_slice(&data.qpos()[BALL_Q]).cast::<f32>();
                let v = frame.rotation
                    * nalgebra::Vector3::from_row_slice(&data.qvel()[BALL_V]).cast::<f32>();
                InferenceCommand::Kick(KickCommand {
                    soft,
                    request: KickRequest {
                        ball_position: point![p.x, p.y],
                        ball_velocity: vector![v.x, v.y],
                        direction: Orientation2::identity(),
                        target_speed: if soft { 1.5 } else { 3.4 },
                        strong: !soft,
                        quick: false,
                    },
                })
            }
        }
    }

    fn sample(self, tick: usize, contact: bool) -> Option<&'static str> {
        match self {
            Self::Walk(_) if tick == SETTLE => Some("steady"),
            Self::Walk(_) if tick > SETTLE && tick.is_multiple_of(30) => Some(match tick {
                ..600 => "start",
                600..1500 => "cruise",
                _ => "stop",
            }),
            Self::Kick { .. } if tick > SETTLE && (contact || tick.is_multiple_of(10)) => {
                Some(if contact { "strike" } else { "kicking" })
            }
            Self::Fall(p) if (p.start..p.recover).contains(&tick) && tick.is_multiple_of(5) => {
                Some("falling")
            }
            Self::Fall(p) if tick > p.recover && tick.is_multiple_of(25) => Some("getting_up"),
            _ => None,
        }
    }
}

struct Export {
    inference: Inference,
    parameters: Arc<Parameters>,
    limits: Limits,
    arms: Arms,
    out: io::BufWriter<io::StdoutLock<'static>>,
}

impl Export {
    fn control(
        &mut self,
        sensor: &SensorFrame,
        velocity: VelocityEstimator,
        request: InferenceCommand,
    ) -> Result<LowCommand> {
        let mut joints = self.inference.step(
            sensor,
            request,
            velocity,
            &self.limits.joint_limits,
            self.limits.walking_velocity_limits,
        )?;
        if !matches!(request, InferenceCommand::GetUp(_)) {
            self.arms.swing(&mut joints);
        }
        Ok(LowCommand {
            motor_commands: joints
                .into_iter()
                .map(|m| MotorCommand {
                    position: m.position,
                    velocity: m.velocity,
                    torque: m.torque,
                    kp: m.kp,
                    kd: m.kd,
                    weight: 1.,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        })
    }

    fn episode(
        &mut self,
        data: &mut Data,
        id: usize,
        action: Action,
        radius: f64,
        head: [f32; 2],
    ) -> Result<()> {
        self.inference.reset();
        data.reset();
        let robot = RobotBinding::new(data, "")?;
        let bodies = ["ball", "left_foot_link", "right_foot_link"].map(|name| {
            data.model()
                .name_to_id(MjtObjBase::mjOBJ_BODY, name)
                .expect("K1 body")
        });
        data.qpos_mut()[2] = 0.555;
        let xy = match action {
            Action::Kick { xy, .. } => xy,
            _ => [20., 0.],
        };
        data.qpos_mut()[BALL_Q].copy_from_slice(&[xy[0], xy[1], radius]);
        robot.reset_joints(data);
        let mut targets: Joints = robot.joint_positions(data).into_iter().collect();
        [targets.head.yaw, targets.head.pitch] = head;
        let mut velocity = VelocityEstimator::default();
        let mut command = LowCommand::default();
        let ticks = match action {
            Action::Walk(_) => 1800,
            Action::Kick { .. } => 1200,
            Action::Fall(p) => p.recover + 2300,
        };
        for tick in 0..ticks {
            if let Action::Fall(p) = action {
                let active = (p.start..p.start + p.duration).contains(&tick);
                data.xfrc_applied_mut()[1][..2].copy_from_slice(if active {
                    &p.force
                } else {
                    &[0.; 2]
                });
            }
            data.forward();
            let obs = robot.observe(data);
            let motors = obs.low_state.serial_motor_states()?;
            let sensor = SensorFrame {
                timestamp: Time::from_nanos(tick as i64 * 2_000_000),
                position: motors.positions(),
                velocity: motors.velocities(),
                orientation: obs.robot_to_world.rotation,
                gyro: obs.low_state.imu_state.angular_velocity,
                last_commanded_position: targets,
            };
            velocity.update(&sensor, &self.parameters);
            let contact = matches!(action, Action::Kick { .. }) && foot_contact(data, bodies);
            if let Some(phase) = action.sample(tick, contact) {
                let pose = json!({
                    "episode": id, "phase":phase, "tick":tick,
                    "radius": radius, "q":data.qpos(), "v":data.qvel(), "support":obs.support,
                });
                writeln!(self.out, "{pose}")?;
            }
            if let Action::Fall(p) = action
                && (p.start..p.recover).contains(&tick)
            {
                robot.apply_damping(data, p.damping);
                targets = sensor.position;
            } else {
                if tick.is_multiple_of(POLICY_PERIOD) {
                    command =
                        self.control(&sensor, velocity.clone(), action.request(data, &obs, tick))?;
                    targets = command.motor_commands.iter().map(|m| m.position).collect();
                }
                robot.apply(data, Some(&command));
            }
            data.step();
            ensure!(data.time() > tick as f64 * 0.002, "simulation reset");
            ensure!(
                data.qpos()[2] + data.qvel()[2].max(0.).powi(2) / (2. * 9.81) < 1.,
                "unstable episode {id}"
            );
        }
        Ok(())
    }
}

fn foot_contact(data: &Data, [ball, left, right]: [usize; 3]) -> bool {
    data.contact().iter().any(|c| {
        let pair = c
            .geom
            .map(|id| data.model().geom_bodyid()[id as usize] as usize);
        pair.contains(&ball) && (pair.contains(&left) || pair.contains(&right))
    })
}

fn actions(rng: &mut StdRng, id: usize) -> [Action; 3] {
    let mut walk = WalkCommand {
        velocity: vector![rng.random_range(-0.75..1.8), rng.random_range(-0.9..0.9)],
        angular_velocity: rng.random_range(-1.9..1.9),
    };
    // Include straight runs near the top of the trained speed envelope.
    if id.is_multiple_of(3) {
        walk.velocity = vector![rng.random_range(1.45..1.8), 0.];
        walk.angular_velocity = 0.;
    }
    let kick = Action::Kick {
        soft: (id + id / 10).is_multiple_of(2),
        xy: [rng.random_range(0.26..0.45), rng.random_range(-0.13..0.13)],
    };
    let angle = rng.random_range(0.0..std::f64::consts::TAU);
    let force = rng.random_range(90.0..175.0);
    let start = rng.random_range(45..85) * POLICY_PERIOD;
    let push = Push {
        walk: if rng.random_bool(0.5) {
            walk
        } else {
            WalkCommand::stand()
        },
        start,
        duration: rng.random_range(70..140),
        recover: start + rng.random_range(90..140) * POLICY_PERIOD,
        force: [force * angle.cos(), force * angle.sin()],
        damping: rng.random_range(0.35..1.5),
    };
    [Action::Walk(walk), kick, Action::Fall(push)]
}

const FIELD_RADII: [f64; 3] = [0.075, 0.095, 0.11];

fn radii(args: impl Iterator<Item = String>) -> Result<Vec<f64>> {
    let mut radii = FIELD_RADII.to_vec();
    for arg in args {
        let radius: f64 = arg.parse()?;
        // Two pools must never match the same query (1e-8 m tolerance).
        ensure!(
            radius.is_finite() && radius > 0. && radii.iter().all(|r| (r - radius).abs() > 2e-8),
            "expected a distinct positive ball radius in metres, got {arg}"
        );
        radii.push(radius);
    }
    Ok(radii)
}

fn main() -> Result<()> {
    #[derive(Deserialize)]
    struct Motion {
        arms: Arms,
    }
    let mut args = env::args().skip(1);
    let stops = serde_json::from_slice(&fs::read(args.next().expect("expected rig.json"))?)?;
    let seed: u64 = args.next().unwrap_or_else(|| "42".into()).parse()?;
    let radii = radii(args)?;
    let mut rng = StdRng::seed_from_u64(seed);
    let base = Path::new("etc/parameters/base");
    let config = fs::read_to_string(base.join("motion_inference.json5"))?;
    let parameters: Arc<Parameters> = Arc::new(serde_json::from_value(json5::from_str(&config)?)?);
    let mut export = Export {
        limits: json5::from_str(&fs::read_to_string(base.join("global.json5"))?)?,
        arms: json5::from_str::<Motion>(&fs::read_to_string(base.join("motion.json5"))?)?.arms,
        inference: Inference::new(
            &parameters.neural_networks_folder,
            &Policy::ALL,
            parameters.clone(),
        )?,
        parameters,
        out: io::BufWriter::new(io::stdout().lock()),
    };
    writeln!(
        export.out,
        "{}",
        json!({"joints": JOINTS, "seed": seed, "radii": radii,
               "mujoco": mujoco_rs::mujoco_version(), "onnx_runtime": ort::info()})
    )?;
    let mut id = 0;
    for (index, radius) in radii.into_iter().enumerate() {
        for friction in [1., 1.1, 1.2, 1.3] {
            let mut data = world(radius, friction, &stops)?;
            for _ in 0..10 {
                let yaw = if rng.random_bool(0.6) {
                    rng.random_range(-0.8..0.8)
                } else {
                    0.
                };
                let pitch = if rng.random_bool(0.2) {
                    rng.random_range(0.1..0.5)
                } else {
                    0.
                };
                // All branches from this initialization keep a common source id.
                for action in actions(&mut rng, id) {
                    if index < FIELD_RADII.len() || matches!(action, Action::Kick { .. }) {
                        export.episode(&mut data, id, action, radius, [yaw, pitch])?;
                    }
                }
                id += 1;
            }
        }
    }
    writeln!(export.out, "{}", json!({"episodes":id}))?;
    export.out.flush()?;
    Ok(())
}
