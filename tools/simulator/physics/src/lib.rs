//! Robot-facing measurements and serial joint control, independent of rendering and ROS-Z.
pub mod ball;
use booster::{CommandType, ImuState, LowCommand, LowState, MotorState};
use color_eyre::eyre::{Result, ensure, eyre};
use coordinate_systems::{Ground, Head, LeftCameraPixel, Robot};
use linear_algebra::{Isometry3, Vector2, vector};
use mujoco_rs::prelude::{MjData, MjModel, MjtObjBase};
use nalgebra::{Matrix3, Quaternion, Rotation3, Translation3, UnitQuaternion};
use projection::{CameraMatrix, Pinhole};

pub type HeadCamera = CameraMatrix<Head, LeftCameraPixel>;

// Serial order: head, left arm, right arm, left leg, right leg. Arm targets match
// fall detection's Prepare readiness pose; ankle targets keep the simulated feet level.
// The floating base is never pinned or teleported.
pub const PREPARE_POSE: [f32; 22] = [
    0.0, 0.0, 0.2, -1.45, 0.0, -0.5, 0.2, 1.45, 0.0, 0.5, -0.2, 0.0, 0.0, 0.4, -0.2, 0.0, -0.2,
    0.0, 0.0, 0.4, -0.2, 0.0,
];

// Booster serial order, also used by Joints::into_iter(). MJCF names differ from Rust names:
// shoulder_yaw = Elbow_Pitch, elbow = Elbow_Yaw, ankle_up/down = Ankle_Pitch/Roll.
pub const JOINTS: [&str; 22] = [
    "AAHead_yaw",
    "Head_pitch",
    "ALeft_Shoulder_Pitch",
    "Left_Shoulder_Roll",
    "Left_Elbow_Pitch",
    "Left_Elbow_Yaw",
    "ARight_Shoulder_Pitch",
    "Right_Shoulder_Roll",
    "Right_Elbow_Pitch",
    "Right_Elbow_Yaw",
    "Left_Hip_Pitch",
    "Left_Hip_Roll",
    "Left_Hip_Yaw",
    "Left_Knee_Pitch",
    "Left_Ankle_Pitch",
    "Left_Ankle_Roll",
    "Right_Hip_Pitch",
    "Right_Hip_Roll",
    "Right_Hip_Yaw",
    "Right_Knee_Pitch",
    "Right_Ankle_Pitch",
    "Right_Ankle_Roll",
];

pub type Data = MjData<Box<MjModel>>;

/// Ground contact forces are shared by every robot's support-foot measurement.
#[derive(Default)]
pub struct GroundContacts {
    touching: Vec<bool>,
}

impl GroundContacts {
    pub fn update(&mut self, data: &Data) {
        self.touching.resize(data.xpos().len(), false);
        self.touching.fill(false);
        let bodies = data.model().geom_bodyid();
        for (index, contact) in data.contact().iter().enumerate() {
            if contact.geom.iter().any(|&id| id < 0) {
                continue;
            }
            let [first, second] = contact.geom.map(|id| bodies[id as usize] as usize);
            let body = match (first, second) {
                (0, body) | (body, 0) => body,
                _ => continue,
            };
            if data.contact_force(index)[0] > 1.0 {
                self.touching[body] = true;
            }
        }
    }
}

pub struct RobotBinding {
    joints: Vec<(usize, usize, usize)>, // position address, velocity address, actuator
    trunk: usize,
    head: usize,
    feet: [usize; 2],
    camera: usize,
    intrinsic: Pinhole,
    image_size: Vector2<LeftCameraPixel>,
    bodies: [usize; 22],
    orientation: usize,
    gyro: usize,
    acceleration: usize,
}

#[derive(Clone)]
pub struct Observation {
    pub robot_to_world: nalgebra::Isometry3<f32>,
    pub camera_housing: usize,
    pub camera_to_world: nalgebra::Isometry3<f32>,
    pub ground_to_world: nalgebra::Isometry3<f32>,
    pub kinematics: kinematics::robot_kinematics::RobotKinematics,
    pub support: Option<types::support_foot::SupportFootState>,
    pub low_state: LowState,
    pub ground_to_robot: Isometry3<Ground, Robot>,
    pub head_to_pixel: HeadCamera,
    pub image_size: Vector2<LeftCameraPixel>,
}

impl Observation {
    pub fn stationary(&mut self) {
        for motor in &mut self.low_state.motor_state_serial {
            motor.velocity = 0.0;
            motor.acceleration = 0.0;
        }
        self.low_state.imu_state.angular_velocity = vector![0.0, 0.0, 0.0];
        let gravity = self.robot_to_world.rotation.inverse() * nalgebra::vector![0.0, 0.0, 9.81];
        self.low_state.imu_state.linear_acceleration = linear_algebra::Vector3::wrap(gravity);
    }
}

impl RobotBinding {
    pub fn new(data: &Data, prefix: &str) -> Result<Self> {
        let model = data.model();
        let id = |kind, name: &str| {
            model
                .name_to_id(kind, &format!("{prefix}{name}"))
                .ok_or_else(|| eyre!("missing MuJoCo object {prefix}{name}"))
        };
        let mut joints = Vec::with_capacity(22);
        for name in JOINTS {
            let joint = id(MjtObjBase::mjOBJ_JOINT, name)?;
            let actuator = id(MjtObjBase::mjOBJ_ACTUATOR, name)?;
            ensure!(
                model.actuator_trnid()[actuator][0] == joint as i32,
                "actuator {name} targets a different joint"
            );
            joints.push((
                model.jnt_qposadr()[joint] as usize,
                model.jnt_dofadr()[joint] as usize,
                actuator,
            ));
        }
        let sensor = |name| -> Result<usize> {
            Ok(model.sensor_adr()[id(MjtObjBase::mjOBJ_SENSOR, name)?] as usize)
        };
        let camera = id(MjtObjBase::mjOBJ_CAMERA, "camera")?;
        let [width, height] = model.cam_resolution()[camera].map(|v| v as f32);
        let fovy = (model.cam_fovy()[camera] as f32).to_radians();
        let focal = height * 0.5 / (fovy * 0.5).tan();
        // Optics stay fixed until a model rebuild creates a new binding.
        let image_size = vector![width, height];
        let intrinsic = Pinhole::new(
            nalgebra::Vector2::repeat(focal),
            linear_algebra::point![0.5 * width, 0.5 * height],
        );
        Ok(Self {
            bodies: [
                id(MjtObjBase::mjOBJ_BODY, "Head_1")?,
                id(MjtObjBase::mjOBJ_BODY, "Head_2")?,
                id(MjtObjBase::mjOBJ_BODY, "Left_Arm_1")?,
                id(MjtObjBase::mjOBJ_BODY, "Left_Arm_2")?,
                id(MjtObjBase::mjOBJ_BODY, "Left_Arm_3")?,
                id(MjtObjBase::mjOBJ_BODY, "left_hand_link")?,
                id(MjtObjBase::mjOBJ_BODY, "Right_Arm_1")?,
                id(MjtObjBase::mjOBJ_BODY, "Right_Arm_2")?,
                id(MjtObjBase::mjOBJ_BODY, "Right_Arm_3")?,
                id(MjtObjBase::mjOBJ_BODY, "right_hand_link")?,
                id(MjtObjBase::mjOBJ_BODY, "Left_Hip_Pitch")?,
                id(MjtObjBase::mjOBJ_BODY, "Left_Hip_Roll")?,
                id(MjtObjBase::mjOBJ_BODY, "Left_Hip_Yaw")?,
                id(MjtObjBase::mjOBJ_BODY, "Left_Shank")?,
                id(MjtObjBase::mjOBJ_BODY, "Left_Ankle_Cross")?,
                id(MjtObjBase::mjOBJ_BODY, "left_foot_link")?,
                id(MjtObjBase::mjOBJ_BODY, "Right_Hip_Pitch")?,
                id(MjtObjBase::mjOBJ_BODY, "Right_Hip_Roll")?,
                id(MjtObjBase::mjOBJ_BODY, "Right_Hip_Yaw")?,
                id(MjtObjBase::mjOBJ_BODY, "Right_Shank")?,
                id(MjtObjBase::mjOBJ_BODY, "Right_Ankle_Cross")?,
                id(MjtObjBase::mjOBJ_BODY, "right_foot_link")?,
            ],
            joints,
            trunk: id(MjtObjBase::mjOBJ_BODY, "Trunk")?,
            head: id(MjtObjBase::mjOBJ_BODY, "Head_2")?,
            feet: [
                id(MjtObjBase::mjOBJ_BODY, "left_foot_link")?,
                id(MjtObjBase::mjOBJ_BODY, "right_foot_link")?,
            ],
            camera,
            intrinsic,
            image_size,
            orientation: sensor("orientation")?,
            gyro: sensor("angular-velocity")?,
            acceleration: sensor("accelerometer")?,
        })
    }

    pub fn validate_command(command: &LowCommand) -> Result<()> {
        ensure!(
            command.command_type == CommandType::Serial,
            "only serial joint commands are supported"
        );
        ensure!(
            command.motor_commands.len() == 22,
            "expected 22 motor commands"
        );
        for motor in &command.motor_commands {
            ensure!(
                motor.command_type == CommandType::Serial,
                "motor command must use serial coordinates"
            );
            ensure!(
                [
                    motor.position,
                    motor.velocity,
                    motor.torque,
                    motor.kp,
                    motor.kd,
                    motor.weight
                ]
                .iter()
                .all(|v| v.is_finite()),
                "non-finite motor command"
            );
            ensure!(motor.kp >= 0.0 && motor.kd >= 0.0, "negative motor gains");
        }
        Ok(())
    }

    pub fn apply(&self, data: &mut Data, command: Option<&LowCommand>) {
        for (index, &(q, v, actuator)) in self.joints.iter().enumerate() {
            let torque = command.map_or(0.0, |command| {
                let motor = &command.motor_commands[index];
                motor.torque as f64
                    + motor.kp as f64 * (motor.position as f64 - data.qpos()[q])
                    + motor.kd as f64 * (motor.velocity as f64 - data.qvel()[v])
            });
            let [minimum, maximum] = data.model().actuator_ctrlrange()[actuator];
            data.ctrl_mut()[actuator] = torque.clamp(minimum, maximum);
        }
    }

    pub fn joint_positions(&self, data: &Data) -> [f32; 22] {
        std::array::from_fn(|index| data.qpos()[self.joints[index].0] as f32)
    }

    pub fn apply_damping(&self, data: &mut Data, kd: f32) {
        for &(_, velocity, actuator) in &self.joints {
            let torque = -f64::from(kd) * data.qvel()[velocity];
            let [minimum, maximum] = data.model().actuator_ctrlrange()[actuator];
            data.ctrl_mut()[actuator] = torque.clamp(minimum, maximum);
        }
    }

    pub fn reset_joints(&self, data: &mut Data) {
        for (&(q, v, actuator), position) in self.joints.iter().zip(PREPARE_POSE) {
            data.qpos_mut()[q] = f64::from(position);
            data.qvel_mut()[v] = 0.0;
            data.ctrl_mut()[actuator] = 0.0;
        }
        data.qacc_warmstart_mut().fill(0.0);
        data.forward();
    }

    pub fn observe(&self, data: &Data) -> Observation {
        let mut contacts = GroundContacts::default();
        contacts.update(data);
        self.observe_with_contacts(data, &contacts)
    }

    pub fn observe_with_contacts(&self, data: &Data, contacts: &GroundContacts) -> Observation {
        let sensors = data.sensordata();
        let orientation = quaternion(&sensors[self.orientation..self.orientation + 4]);
        let (roll, pitch, yaw) = orientation.euler_angles();
        let serial = self
            .joints
            .iter()
            .map(|&(q, v, _)| MotorState {
                command_type: CommandType::Serial,
                position: data.qpos()[q] as f32,
                velocity: data.qvel()[v] as f32,
                acceleration: data.qacc()[v] as f32,
                torque: data.qfrc_actuator()[v] as f32,
                // MuJoCo has no motor temperature or packet loss model.
                ..Default::default()
            })
            .collect();
        let low_state = LowState {
            imu_state: ImuState {
                roll_pitch_yaw: vector![roll, pitch, yaw],
                angular_velocity: vector![
                    sensors[self.gyro] as f32,
                    sensors[self.gyro + 1] as f32,
                    sensors[self.gyro + 2] as f32
                ],
                linear_acceleration: vector![
                    sensors[self.acceleration] as f32,
                    sensors[self.acceleration + 1] as f32,
                    sensors[self.acceleration + 2] as f32
                ],
            },
            motor_state_serial: serial,
            // The MJCF models serial ankles; it does not model the parallel linkage motors.
            motor_state_parallel: Vec::new(),
        };
        let robot_to_world = body_pose(data, self.trunk);
        let world_to_robot = robot_to_world.inverse();
        let head_to_world = body_pose(data, self.head);
        let [left, right] = self.feet.map(|id| data.xpos()[id]);
        let ground_to_world = ground_pose(robot_to_world, left, right);
        let ground_to_robot = Isometry3::wrap(world_to_robot * ground_to_world);
        // MuJoCo already supplies a rotation. Iterative extraction can return identity at 180°.
        let camera_rotation = Rotation3::from_matrix_unchecked(Matrix3::from_row_slice(
            &data.cam_xmat()[self.camera].map(|v| v as f32),
        ));
        // MuJoCo camera: right, up, backwards. Projection camera: right, down, forwards.
        let camera_to_world = nalgebra::Isometry3::from_parts(
            Translation3::from(nalgebra::Vector3::from(
                data.cam_xpos()[self.camera].map(|v| v as f32),
            )),
            UnitQuaternion::from_rotation_matrix(&camera_rotation)
                * UnitQuaternion::from_euler_angles(std::f32::consts::PI, 0.0, 0.0),
        );
        let head_to_pixel = HeadCamera::new(
            Isometry3::wrap(camera_to_world.inverse() * head_to_world),
            self.intrinsic,
        );
        let relative = self.bodies.map(|id| world_to_robot * body_pose(data, id));
        let mut kinematics = kinematics::robot_kinematics::RobotKinematics::default();
        kinematics.head.neck_to_robot = Isometry3::wrap(relative[0]);
        kinematics.head.head_to_robot = Isometry3::wrap(relative[1]);
        kinematics.left_arm.inner_shoulder_to_robot = Isometry3::wrap(relative[2]);
        kinematics.left_arm.outer_shoulder_to_robot = Isometry3::wrap(relative[3]);
        kinematics.left_arm.upper_arm_to_robot = Isometry3::wrap(relative[4]);
        kinematics.left_arm.forearm_to_robot = Isometry3::wrap(relative[5]);
        kinematics.right_arm.inner_shoulder_to_robot = Isometry3::wrap(relative[6]);
        kinematics.right_arm.outer_shoulder_to_robot = Isometry3::wrap(relative[7]);
        kinematics.right_arm.upper_arm_to_robot = Isometry3::wrap(relative[8]);
        kinematics.right_arm.forearm_to_robot = Isometry3::wrap(relative[9]);
        kinematics.left_leg.pelvis_to_robot = Isometry3::wrap(relative[10]);
        kinematics.left_leg.hip_to_robot = Isometry3::wrap(relative[11]);
        kinematics.left_leg.thigh_to_robot = Isometry3::wrap(relative[12]);
        kinematics.left_leg.tibia_to_robot = Isometry3::wrap(relative[13]);
        kinematics.left_leg.ankle_to_robot = Isometry3::wrap(relative[14]);
        kinematics.left_leg.foot_to_robot = Isometry3::wrap(relative[15]);
        kinematics.right_leg.pelvis_to_robot = Isometry3::wrap(relative[16]);
        kinematics.right_leg.hip_to_robot = Isometry3::wrap(relative[17]);
        kinematics.right_leg.thigh_to_robot = Isometry3::wrap(relative[18]);
        kinematics.right_leg.tibia_to_robot = Isometry3::wrap(relative[19]);
        kinematics.right_leg.ankle_to_robot = Isometry3::wrap(relative[20]);
        kinematics.right_leg.foot_to_robot = Isometry3::wrap(relative[21]);
        kinematics.left_leg.sole_to_robot = Isometry3::wrap(
            relative[15]
                * nalgebra::Isometry3::from(nalgebra::Translation3::from(
                    kinematics::robot_dimensions::RobotDimensions::LEFT_FOOT_TO_LEFT_SOLE.inner,
                )),
        );
        kinematics.right_leg.sole_to_robot = Isometry3::wrap(
            relative[21]
                * nalgebra::Isometry3::from(nalgebra::Translation3::from(
                    kinematics::robot_dimensions::RobotDimensions::RIGHT_FOOT_TO_RIGHT_SOLE.inner,
                )),
        );
        use types::support_foot::SupportFootState;
        let support = match self.feet.map(|body| contacts.touching[body]) {
            [true, true] => Some(SupportFootState::Both),
            [true, false] => Some(SupportFootState::Left),
            [false, true] => Some(SupportFootState::Right),
            _ => None,
        };
        Observation {
            robot_to_world,
            camera_housing: self.head,
            camera_to_world,
            ground_to_world,
            kinematics,
            support,
            low_state,
            ground_to_robot,
            head_to_pixel,
            image_size: self.image_size,
        }
    }
}

fn quaternion(q: &[f64]) -> UnitQuaternion<f32> {
    UnitQuaternion::new_normalize(Quaternion::new(
        q[0] as f32,
        q[1] as f32,
        q[2] as f32,
        q[3] as f32,
    ))
}

fn body_pose(data: &Data, id: usize) -> nalgebra::Isometry3<f32> {
    body_transform(data.xpos()[id], data.xquat()[id])
}

pub fn body_transform(position: [f64; 3], rotation: [f64; 4]) -> nalgebra::Isometry3<f32> {
    nalgebra::Isometry3::from_parts(
        Translation3::from(nalgebra::Vector3::from(position.map(|v| v as f32))),
        quaternion(&rotation),
    )
}

pub fn ground_pose(
    robot_to_world: nalgebra::Isometry3<f32>,
    left: [f64; 3],
    right: [f64; 3],
) -> nalgebra::Isometry3<f32> {
    // Ground is robot-relative, centred between the feet on the field plane, with robot yaw.
    let yaw = robot_to_world.rotation.euler_angles().2;
    nalgebra::Isometry3::from_parts(
        Translation3::new(
            ((left[0] + right[0]) * 0.5) as f32,
            ((left[1] + right[1]) * 0.5) as f32,
            0.0,
        ),
        UnitQuaternion::from_euler_angles(0.0, 0.0, yaw),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use booster::JointsMotorState;
    use mujoco_rs::prelude::MjSpec;

    fn model() -> Data {
        let mut spec = MjSpec::from_xml(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../assets/k1_robot.xml"
        ))
        .unwrap();
        let model = spec.compile().unwrap();
        let mut data = MjData::new(Box::new(model));
        data.forward();
        data
    }

    #[test]
    fn cached_optics_preserve_camera_geometry_across_motion_and_rebinding() {
        fn compare_camera(binding: &RobotBinding, data: &Data) {
            let observation = binding.observe(data);
            let robot = body_pose(data, binding.trunk);
            let [left, right] = binding.feet.map(|id| data.xpos()[id]);
            let ground = Isometry3::wrap(robot.inverse() * ground_pose(robot, left, right));
            let [width, height] = data.model().cam_resolution()[binding.camera].map(|v| v as f32);
            let fovy = (data.model().cam_fovy()[binding.camera] as f32).to_radians();
            let focal = height * 0.5 / (fovy * 0.5).tan();
            assert_eq!(observation.image_size, vector![width, height]);
            assert_eq!(
                observation.head_to_pixel.intrinsic,
                Pinhole::new(
                    nalgebra::vector![focal, focal],
                    linear_algebra::point![width / 2.0, height / 2.0],
                )
            );
            let composed = observation.head_to_pixel
                * observation.kinematics.head.head_to_robot.inverse()
                * observation.ground_to_robot;
            let physical = observation.camera_to_world.inverse() * observation.ground_to_world;
            assert!(
                (composed.extrinsic.inner.to_homogeneous() - physical.to_homogeneous()).norm()
                    < 1e-5
            );
            assert_eq!(observation.ground_to_robot, ground);
        }

        let mut data = model();
        let binding = RobotBinding::new(&data, "").unwrap();
        for i in 0..5 {
            let angle = i as f64 * 0.2;
            let rotation = UnitQuaternion::from_euler_angles(angle, -angle * 0.5, angle * 2.0);
            data.qpos_mut()[3..7]
                .copy_from_slice(&[rotation.w, rotation.i, rotation.j, rotation.k]);
            for (j, &(q, _, _)) in binding.joints.iter().enumerate() {
                data.qpos_mut()[q] = angle * ((j % 3) as f64 - 1.0);
            }
            data.forward();
            compare_camera(&binding, &data);
        }

        // Camera optics can change with a new model. Rebinding must refresh the cache.
        // These fields do not change the model/data allocation or indexing.
        unsafe {
            let model = data.model_mut();
            model.cam_resolution_mut()[binding.camera] = [800, 600];
            model.cam_fovy_mut()[binding.camera] = 73.0;
        }
        let rebound = RobotBinding::new(&data, "").unwrap();
        compare_camera(&rebound, &data);
        assert_ne!(rebound.intrinsic, binding.intrinsic);
    }

    #[test]
    fn ground_contacts_are_per_body_and_clear_when_contact_ends() {
        let mut spec = MjSpec::from_xml_string(
            r#"<mujoco><worldbody>
              <geom type="plane" size="0 0 .01"/>
              <body name="first" pos="-.3 0 .049"><freejoint/><geom type="box" size=".05 .05 .05" mass="1"/></body>
              <body name="second" pos=".3 0 1"><freejoint/><geom type="box" size=".05 .05 .05" mass="1"/></body>
            </worldbody></mujoco>"#,
        ).unwrap();
        let mut data = MjData::new(Box::new(spec.compile().unwrap()));
        data.forward();
        let first = data
            .model()
            .name_to_id(MjtObjBase::mjOBJ_BODY, "first")
            .unwrap();
        let second = data
            .model()
            .name_to_id(MjtObjBase::mjOBJ_BODY, "second")
            .unwrap();
        let mut contacts = GroundContacts::default();
        contacts.update(&data);
        assert!(contacts.touching[first]);
        assert!(!contacts.touching[second]);

        data.qpos_mut()[2] = 1.0;
        data.qpos_mut()[9] = 0.049;
        data.forward();
        contacts.update(&data);
        assert!(!contacts.touching[first]);
        assert!(contacts.touching[second]);
    }

    #[test]
    fn low_state_uses_measured_serial_order_and_imu() {
        let mut data = model();
        let binding = RobotBinding::new(&data, "").unwrap();
        for (i, &(q, v, _)) in binding.joints.iter().enumerate() {
            data.qpos_mut()[q] = i as f64 * 0.01;
            data.qvel_mut()[v] = -(i as f64) * 0.02;
        }
        data.forward();
        let observation = binding.observe(&data);
        assert_eq!(observation.low_state.motor_state_serial.len(), 22);
        assert!(observation.low_state.motor_state_parallel.is_empty());
        for (i, state) in observation.low_state.motor_state_serial.iter().enumerate() {
            assert!((state.position - i as f32 * 0.01).abs() < 1e-6);
            assert!((state.velocity + i as f32 * 0.02).abs() < 1e-6);
        }
        let motors = observation.low_state.serial_motor_states().unwrap();
        assert!((motors.left_arm.shoulder_yaw.position - 0.04).abs() < 1e-6);
        assert!((motors.left_leg.ankle_up.position - 0.14).abs() < 1e-6);
        let imu = observation.low_state.imu_state;
        assert!(imu.roll_pitch_yaw.inner.iter().all(|v| v.is_finite()));
        assert_eq!(
            imu.angular_velocity.inner.as_slice(),
            &data.sensordata()[binding.gyro..binding.gyro + 3]
                .iter()
                .map(|v| *v as f32)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn serial_pd_and_feedforward_are_clamped_and_drive_physics() {
        let mut data = model();
        let binding = RobotBinding::new(&data, "").unwrap();
        let mut command = LowCommand {
            command_type: CommandType::Serial,
            motor_commands: vec![booster::MotorCommand::default(); 22],
        };
        let (q, v, actuator) = binding.joints[0];
        data.qpos_mut()[q] = 0.1;
        data.qvel_mut()[v] = -0.2;
        command.motor_commands[0] = booster::MotorCommand {
            command_type: CommandType::Serial,
            position: 0.2,
            velocity: 0.3,
            torque: 1.0,
            kp: 10.0,
            kd: 2.0,
            weight: 1.0,
        };
        RobotBinding::validate_command(&command).unwrap();
        binding.apply(&mut data, Some(&command));
        assert!((data.ctrl()[actuator] - 3.0).abs() < 1e-6);
        data.step();
        assert_ne!(data.qvel()[v], -0.2);
        command.motor_commands[0].torque = 1000.0;
        binding.apply(&mut data, Some(&command));
        assert_eq!(data.ctrl()[actuator], 6.0);
        binding.apply(&mut data, None);
        assert_eq!(data.ctrl()[actuator], 0.0);
    }

    #[test]
    fn physical_kinematics_match_production_joint_and_sole_frames() {
        let mut data = model();
        let binding = RobotBinding::new(&data, "").unwrap();
        binding.reset_joints(&mut data);
        let sample = binding.observe(&data);
        let joints = sample.low_state.serial_motor_states().unwrap().positions();
        let pairs = [
            (
                sample.kinematics.head.head_to_robot.inner,
                kinematics::forward::head_to_robot(&joints.head).inner,
            ),
            (
                sample.kinematics.left_leg.sole_to_robot.inner,
                kinematics::forward::left_sole_to_robot(&joints.left_leg).inner,
            ),
            (
                sample.kinematics.right_leg.sole_to_robot.inner,
                kinematics::forward::right_sole_to_robot(&joints.right_leg).inner,
            ),
        ];
        for (physical, computed) in pairs {
            assert!((physical.translation.vector - computed.translation.vector).norm() < 1e-5);
            assert!(physical.rotation.angle_to(&computed.rotation) < 1e-5);
        }
        let mut frozen = sample.clone();
        frozen.stationary();
        assert_eq!(
            frozen.low_state.imu_state.angular_velocity,
            vector![0.0, 0.0, 0.0]
        );
        assert!(
            frozen
                .low_state
                .motor_state_serial
                .iter()
                .all(|motor| motor.velocity == 0.0)
        );
        assert_eq!(
            frozen.low_state.motor_state_serial[0].position,
            sample.low_state.motor_state_serial[0].position
        );
    }

    #[test]
    fn rejects_wrong_coordinates_lengths_and_nonfinite_commands() {
        let mut command = LowCommand::default();
        assert!(RobotBinding::validate_command(&command).is_err());
        command.motor_commands = vec![booster::MotorCommand::default(); 22];
        assert!(RobotBinding::validate_command(&command).is_ok());
        command.command_type = CommandType::Parallel;
        assert!(RobotBinding::validate_command(&command).is_err());
        command.command_type = CommandType::Serial;
        command.motor_commands[3].position = f32::NAN;
        assert!(RobotBinding::validate_command(&command).is_err());
    }

    #[test]
    fn camera_mount_matches_kinematics_at_both_sideline_headings() {
        use std::f64::consts::FRAC_PI_2;

        let mut data = model();
        let binding = RobotBinding::new(&data, "").unwrap();
        // The base camera_matrix_calculator mounting pitch is expressed in degrees.
        let mount = kinematics::forward::head_to_camera((-0.212_581_1_f32).to_radians()).inner;
        for yaw in [0.0, FRAC_PI_2, -FRAC_PI_2] {
            let rotation = UnitQuaternion::from_euler_angles(0.0, 0.0, yaw);
            data.qpos_mut()[3..7]
                .copy_from_slice(&[rotation.w, rotation.i, rotation.j, rotation.k]);
            data.forward();

            let measured = binding.observe(&data).head_to_pixel.extrinsic.inner;
            assert!(
                measured.rotation.angle_to(&mount.rotation) < 1e-5,
                "yaw {yaw}"
            );
            assert!(
                (measured.translation.vector - mount.translation.vector).norm() < 1e-5,
                "yaw {yaw}"
            );
        }
    }

    #[test]
    fn camera_projects_its_forward_axis_to_model_image_center() {
        let data = model();
        let binding = RobotBinding::new(&data, "").unwrap();
        let observation = binding.observe(&data);
        let camera = observation.head_to_pixel;
        assert_eq!(observation.image_size.inner.as_slice(), &[640.0, 544.0]);
        assert!(
            ((2.0 * (observation.image_size.y() / (2.0 * camera.intrinsic.focals.y)).atan())
                .to_degrees()
                - 94.0)
                .abs()
                < 1e-4
        );
        let robot_to_head = observation.kinematics.head.head_to_robot.inverse();
        let expected = body_pose(&data, binding.head).inverse() * body_pose(&data, binding.trunk);
        assert!(
            (robot_to_head.inner.translation.vector - expected.translation.vector).norm() < 1e-5
        );
        assert!(robot_to_head.inner.rotation.angle_to(&expected.rotation) < 1e-5);
        let camera_position = nalgebra::Point3::from(nalgebra::Vector3::from(
            data.cam_xpos()[binding.camera].map(|v| v as f32),
        ));
        let rotation = Matrix3::from_row_slice(&data.cam_xmat()[binding.camera].map(|v| v as f32));
        let ahead_in_world = camera_position - rotation.column(2) * 2.0;
        let head_point = body_pose(&data, binding.head).inverse() * ahead_in_world;
        let camera_point = camera.extrinsic.inner * head_point;
        assert!((camera_point.z - 2.0).abs() < 1e-5);
        let pixel = camera
            .project(linear_algebra::Point3::wrap(head_point))
            .unwrap();
        assert!((pixel.x() - 320.0).abs() < 1e-3);
        assert!((pixel.y() - 272.0).abs() < 1e-3);
    }

    #[test]
    fn ground_is_relative_to_robot_yaw_and_feet_on_field_plane() {
        let robot = nalgebra::Isometry3::from_parts(
            Translation3::new(4.0, 3.0, 0.7),
            UnitQuaternion::from_euler_angles(0.2, -0.1, 1.0),
        );
        let ground = ground_pose(robot, [4.1, 3.2, 0.04], [3.9, 2.8, 0.02]);
        assert_eq!(ground.translation.vector, nalgebra::vector![4.0, 3.0, 0.0]);
        assert!((ground.rotation.euler_angles().2 - 1.0).abs() < 1e-6);
        let transformed_robot = ground.inverse() * robot;
        assert!(transformed_robot.translation.x.abs() < 1e-6);
        assert!((transformed_robot.translation.z - 0.7).abs() < 1e-6);
        assert!(transformed_robot.rotation.euler_angles().2.abs() < 1e-6);
    }
}
