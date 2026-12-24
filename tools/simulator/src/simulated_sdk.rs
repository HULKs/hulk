//! Simulator-side replacement for the manufacturer's mode, joint and LED controllers.
use booster::{LedColor, LowCommand, RobotMode, RpcReqMsg, RpcRespMsg};
use color_eyre::{Result, eyre::eyre};
use mujoco_rs::prelude::{MjData, MjModel};
#[cfg(test)]
use ros_z::prelude::Context;
use tokio::sync::watch;

use crate::robot_io::RobotBinding;

#[derive(Clone, Debug)]
pub struct Control {
    pub mode: RobotMode,
    pub command: Option<LowCommand>,
    generation: u64,
    command_sequence: u64,
    /// None means no active LED override; firmware-owned colors are not simulated.
    pub led: Option<LedColor>,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            mode: RobotMode::Damping,
            command: None,
            generation: 0,
            command_sequence: 0,
            led: None,
        }
    }
}

impl Control {
    pub(crate) fn command_sequence(&self) -> u64 {
        self.command_sequence
    }

    pub(crate) fn actuator_cycle_ready(&self, previous: u64) -> bool {
        self.mode != RobotMode::Custom
            || self.command.is_none()
            || self.command_sequence != previous
    }

    pub(crate) fn supports_standing(&self) -> bool {
        self.mode == RobotMode::Custom
            && self.command.as_ref().is_some_and(|command| {
                command.motor_commands.len() == 22
                    && command.motor_commands[10..]
                        .iter()
                        .all(|motor| motor.kp > 0.0)
            })
    }

    fn change_mode(&mut self, mode: RobotMode) {
        if self.mode != mode {
            self.mode = mode;
            self.generation += 1;
            // Custom resumes only after a new joint packet. In particular, an old
            // walking target must not survive Damping -> Prepare -> Custom.
            self.command = None;
        }
    }
}

// Custom control includes standing balance, not only locomotion. A packet must
// arrive between physics ticks even when the behavior command itself is unchanged.
pub(crate) async fn finish_actuator_cycle(
    mut updates: watch::Receiver<Control>,
    previous: u64,
    stopped: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        if updates.borrow_and_update().actuator_cycle_ready(previous)
            || stopped.load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("Timed out waiting for a fresh simulator actuator packet".into());
        }
        match tokio::time::timeout(std::time::Duration::from_millis(1), updates.changed()).await {
            Ok(Ok(())) | Err(_) => {}
            Ok(Err(_)) => return Err("Simulator actuator sender stopped".into()),
        }
    }
}

pub async fn subscribe(
    session: &zenoh::Session,
) -> Result<(
    watch::Receiver<Control>,
    impl Future<Output = Result<()>> + Send + 'static,
)> {
    // Subscribe before starting hardware_interface so its first mode request is not lost.
    let requests = session
        .declare_subscriber("rt/LocoApiTopicReq")
        .await
        .map_err(|e| eyre!("{e}"))?;
    let lights = session
        .declare_subscriber("rt/LightControlApiTopicReq")
        .await
        .map_err(|e| eyre!("{e}"))?;
    let joints = session
        .declare_subscriber("rt/joint_ctrl")
        .await
        .map_err(|e| eyre!("{e}"))?;
    let session = session.clone();
    let (updates, control) = watch::channel(Control::default());
    let task = async move {
        let mut control = Control::default();
        loop {
            tokio::select! {
                sample = requests.recv_async() => {
                    let sample = sample.map_err(|error| eyre!("{error}"))?;
                    let request = match cdr::deserialize::<RpcReqMsg>(&sample.payload().to_bytes()) {
                        Ok(request) => request,
                        Err(error) => {
                            log::warn!("invalid simulator SDK request: {error}");
                            continue;
                        }
                    };
                    if serde_json::from_str::<serde_json::Value>(&request.header)
                        .is_ok_and(|header| header["api_id"] == 2017) {
                        let body = serde_json::json!({"mode": i32::from(control.mode)}).to_string();
                        respond(&session, "rt/LocoApiTopicResp", request.uuid, Some(body)).await;
                        continue;
                    }
                    let mode = requested_mode(&request);
                    if let Some(mode) = mode {
                        if control.mode != mode {
                            // Drop packets queued under the previous owner, including
                            // hardware_interface's packet sent just before Custom.
                            while let Ok(Some(_)) = joints.try_recv() {}
                        }
                        control.change_mode(mode);
                        // Publish the new ownership before acknowledging the mode change.
                        updates.send_replace(control.clone());
                    }
                    respond(&session, "rt/LocoApiTopicResp", request.uuid, mode.map(|_| String::new())).await;
                }
                sample = lights.recv_async() => {
                    let sample = sample.map_err(|error| eyre!("{error}"))?;
                    let request = match cdr::deserialize::<RpcReqMsg>(&sample.payload().to_bytes()) {
                        Ok(request) => request,
                        Err(error) => {
                            log::warn!("invalid simulator LED request: {error}");
                            continue;
                        }
                    };
                    let led = requested_led(&request);
                    if let Ok(color) = led.as_ref() {
                        control.led = *color;
                        updates.send_replace(control.clone());
                    }
                    respond(&session, "rt/LightControlApiTopicResp", request.uuid, led.ok().map(|_| String::new())).await;
                }
                sample = joints.recv_async() => {
                    let sample = sample.map_err(|error| eyre!("{error}"))?;
                    if control.mode != RobotMode::Custom {
                        continue;
                    }
                    match cdr::deserialize::<LowCommand>(&sample.payload().to_bytes())
                        .map_err(|e| eyre!("{e}"))
                        .and_then(|command| {
                            RobotBinding::validate_command(&command)?;
                            Ok(command)
                        }) {
                        Ok(command) => {
                            control.command_sequence = control.command_sequence.wrapping_add(1);
                            control.command = Some(command);
                            updates.send_replace(control.clone());
                        }
                        Err(error) => log::warn!("invalid rt/joint_ctrl command: {error:#}"),
                    }
                }
            }
        }
    };
    Ok((control, task))
}

async fn respond(session: &zenoh::Session, topic: &str, uuid: String, body: Option<String>) {
    let response = RpcRespMsg {
        uuid,
        header: serde_json::json!({"status": if body.is_some() { 0 } else { 1 }}).to_string(),
        body: body.unwrap_or_else(|| "Unsupported simulator SDK request".into()),
    };
    let result = async {
        let bytes = cdr::serialize::<_, _, cdr::CdrLe>(&response, cdr::Infinite)?;
        session.put(topic, bytes).await.map_err(|e| eyre!("{e}"))?;
        Ok::<_, color_eyre::Report>(())
    }
    .await;
    if let Err(error) = result {
        log::warn!("simulator SDK response failed: {error:#}");
    }
}

fn requested_led(request: &RpcReqMsg) -> Result<Option<LedColor>> {
    let header: serde_json::Value = serde_json::from_str(&request.header)?;
    match header["api_id"].as_i64() {
        Some(2000) => Ok(Some(serde_json::from_str(&request.body)?)),
        Some(2001) => Ok(None),
        _ => Err(eyre!("unsupported LED API")),
    }
}

fn requested_mode(request: &RpcReqMsg) -> Option<RobotMode> {
    let header: serde_json::Value = serde_json::from_str(&request.header).ok()?;
    let body: serde_json::Value = serde_json::from_str(&request.body).ok()?;
    if header["api_id"].as_i64()? != 2000 {
        return None;
    }
    match body["mode"].as_i64()? {
        0 => Some(RobotMode::Damping),
        1 => Some(RobotMode::Prepare),
        3 => Some(RobotMode::Custom),
        _ => None,
    }
}

// Simulator approximations, not Booster's proprietary gains or preparation trajectory.
const DAMPING_KD: f32 = 1.0;
const PREPARE_SECONDS: f64 = 2.0;
// Serial order: head, left arm, right arm, left leg, right leg. Arm targets match
// fall detection's Prepare readiness pose; ankle targets keep the simulated feet level.
// The floating base is never pinned or teleported.
pub(crate) const PREPARE_POSE: [f32; 22] = [
    0.0, 0.0, 0.2, -1.45, 0.0, -0.5, 0.2, 1.45, 0.0, 0.5, -0.2, 0.0, 0.0, 0.4, -0.2, 0.0, -0.2,
    0.0, 0.0, 0.4, -0.2, 0.0,
];

#[derive(Default)]
pub struct Controller {
    prepare: Option<Prepare>,
}

struct Prepare {
    generation: u64,
    start_time: f64,
    start_positions: [f32; 22],
}

impl Controller {
    pub fn apply(
        &mut self,
        robot: &RobotBinding,
        data: &mut MjData<Box<MjModel>>,
        control: &Control,
    ) {
        match control.mode {
            RobotMode::Prepare => {
                let prepare = self.prepare.get_or_insert_with(|| Prepare {
                    generation: control.generation,
                    start_time: data.time(),
                    start_positions: robot.joint_positions(data),
                });
                if prepare.generation != control.generation {
                    *prepare = Prepare {
                        generation: control.generation,
                        start_time: data.time(),
                        start_positions: robot.joint_positions(data),
                    };
                }
                let progress =
                    ((data.time() - prepare.start_time) / PREPARE_SECONDS).clamp(0.0, 1.0) as f32;
                let blend = progress * progress * (3.0 - 2.0 * progress);
                let command = LowCommand {
                    motor_commands: PREPARE_POSE
                        .iter()
                        .enumerate()
                        .map(|(index, &target)| {
                            let (kp, kd) = match index {
                                0..2 => (10.0, 1.2),
                                // The light arm joints need lower explicit damping at
                                // the 2 ms physics timestep to avoid torque oscillation.
                                2..10 => (20.0, 0.5),
                                _ => (80.0, 4.0),
                            };
                            booster::MotorCommand {
                                position: prepare.start_positions[index]
                                    + blend * (target - prepare.start_positions[index]),
                                kp,
                                kd,
                                weight: 1.0,
                                ..Default::default()
                            }
                        })
                        .collect(),
                    ..Default::default()
                };
                robot.apply(data, Some(&command));
            }
            RobotMode::Custom if control.command.is_some() => {
                self.prepare = None;
                robot.apply(data, control.command.as_ref());
            }
            _ => {
                self.prepare = None;
                // Also damp while waiting for the first Custom packet.
                robot.apply_damping(data, DAMPING_KD);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn custom_control_waits_for_a_joint_packet_not_an_led_update() {
        let (sender, receiver) = watch::channel(Control {
            mode: RobotMode::Custom,
            command: Some(LowCommand::default()),
            command_sequence: 7,
            ..Default::default()
        });
        let stopped = std::sync::atomic::AtomicBool::new(false);
        let cycle = finish_actuator_cycle(receiver, 7, &stopped);
        tokio::pin!(cycle);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(5), &mut cycle)
                .await
                .is_err()
        );
        sender.send_modify(|control| control.led = Some(LedColor { r: 255, g: 0, b: 0 }));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(5), &mut cycle)
                .await
                .is_err()
        );
        sender.send_modify(|control| control.command_sequence += 1);
        cycle.await.unwrap();
    }

    #[tokio::test]
    async fn stale_custom_packet_has_a_bounded_wait() {
        let (_sender, receiver) = watch::channel(Control {
            mode: RobotMode::Custom,
            command: Some(LowCommand::default()),
            ..Default::default()
        });
        let stopped = std::sync::atomic::AtomicBool::new(false);
        let result = finish_actuator_cycle(receiver, 0, &stopped).await;
        assert_eq!(
            result.unwrap_err(),
            "Timed out waiting for a fresh simulator actuator packet"
        );
    }

    #[tokio::test]
    async fn actuator_wait_exits_on_mode_change_cancellation_or_closed_sender() {
        for action in 0..3 {
            let (sender, receiver) = watch::channel(Control {
                mode: RobotMode::Custom,
                command: Some(LowCommand::default()),
                ..Default::default()
            });
            let stopped = std::sync::atomic::AtomicBool::new(false);
            let cycle = finish_actuator_cycle(receiver, 0, &stopped);
            tokio::pin!(cycle);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(2), &mut cycle)
                    .await
                    .is_err()
            );
            match action {
                0 => sender.send_modify(|control| control.change_mode(RobotMode::Damping)),
                1 => stopped.store(true, std::sync::atomic::Ordering::Release),
                _ => drop(sender),
            }
            let result = tokio::time::timeout(std::time::Duration::from_millis(20), cycle)
                .await
                .unwrap();
            assert_eq!(result.is_ok(), action != 2);
        }
    }

    use mujoco_rs::prelude::{MjData, MjSpec, MjtGeomBase, MjtObjBase};
    use ros_z::{parameter::NodeParametersExt, prelude::ContextBuilder};
    use std::time::Duration;

    async fn request(context: &Context, api: i32, mode: i32) -> bool {
        let responses = context
            .session()
            .declare_subscriber("rt/LocoApiTopicResp")
            .await
            .unwrap();
        let request = RpcReqMsg {
            uuid: "mode-test".into(),
            header: serde_json::json!({"api_id": api}).to_string(),
            body: serde_json::json!({"mode": mode}).to_string(),
        };
        let bytes = cdr::serialize::<_, _, cdr::CdrLe>(&request, cdr::Infinite).unwrap();
        context
            .session()
            .put("rt/LocoApiTopicReq", bytes)
            .await
            .unwrap();
        let response = tokio::time::timeout(Duration::from_secs(2), responses.recv_async())
            .await
            .unwrap()
            .unwrap();
        let response: RpcRespMsg = cdr::deserialize(&response.payload().to_bytes()).unwrap();
        assert_eq!(response.uuid, request.uuid);
        let header: serde_json::Value = serde_json::from_str(&response.header).unwrap();
        header["status"] == 0
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn booster_sessions_keep_commands_private() {
        let a = crate::transport::booster_session().await.unwrap();
        let b = crate::transport::booster_session().await.unwrap();
        assert!(a.info().locators().await.is_empty());
        let local = a.declare_subscriber("rt/joint_ctrl").await.unwrap();
        let other = b.declare_subscriber("rt/joint_ctrl").await.unwrap();
        a.put("rt/joint_ctrl", "command").await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), local.recv_async())
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), other.recv_async())
                .await
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sdk_modes_take_ownership_and_discard_old_custom_targets() {
        let context = ContextBuilder::isolated_for_test()
            .with_namespace("/sdk_test")
            .build()
            .await
            .unwrap();
        let (mut control, task) = subscribe(context.session()).await.unwrap();
        let task = tokio::spawn(task);
        assert_eq!(control.borrow().mode, RobotMode::Damping);
        assert!(request(&context, 2000, 3).await);
        assert_eq!(control.borrow_and_update().mode, RobotMode::Custom);
        let loco = hardware_interface::LocoClient::new(context.session())
            .await
            .unwrap();
        assert_eq!(
            loco.get_mode(Duration::from_secs(2)).await.unwrap(),
            RobotMode::Custom
        );
        let command = LowCommand {
            motor_commands: vec![
                booster::MotorCommand {
                    position: 0.5,
                    kp: 40.0,
                    ..Default::default()
                };
                22
            ],
            ..Default::default()
        };
        let bytes = cdr::serialize::<_, _, cdr::CdrLe>(&command, cdr::Infinite).unwrap();
        context.session().put("rt/joint_ctrl", bytes).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), control.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            control.borrow().command.as_ref().unwrap().motor_commands[0].kp,
            40.0
        );
        assert_eq!(control.borrow().command_sequence(), 1);
        control.borrow_and_update();
        let bytes = cdr::serialize::<_, _, cdr::CdrLe>(&command, cdr::Infinite).unwrap();
        context.session().put("rt/joint_ctrl", bytes).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), control.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(control.borrow().command_sequence(), 2);
        // RPC retries must not clear an accepted packet or restart a Prepare trajectory.
        let generation = control.borrow().generation;
        assert!(request(&context, 2000, 3).await);
        assert_eq!(control.borrow().generation, generation);
        assert!(control.borrow().command.is_some());
        assert_eq!(control.borrow().command_sequence(), 2);
        assert!(request(&context, 2000, 0).await);
        assert_eq!(control.borrow().mode, RobotMode::Damping);
        assert!(control.borrow().command.is_none());
        assert!(request(&context, 2000, 1).await);
        assert_eq!(control.borrow().mode, RobotMode::Prepare);
        let generation = control.borrow().generation;
        assert!(!request(&context, 2000, 2).await);
        assert!(!request(&context, 2001, 0).await);
        assert!(request(&context, 2000, 1).await);
        assert_eq!(control.borrow().generation, generation);
        assert!(request(&context, 2000, 3).await);
        assert!(
            control.borrow().command.is_none(),
            "must wait for a fresh Custom packet"
        );
        task.abort();
        let _ = task.await;
        context.shutdown().unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn led_handler_reaches_simulated_hardware_and_blinks() {
        use led_handler::DefaultLEDColors;
        use ros_z::{prelude::QosProfile, qos::QosDurability};
        use std::sync::Arc;
        use tokio_util::task::AbortOnDropHandle;
        use types::primary_state::PrimaryState;

        let context = Arc::new(
            ContextBuilder::isolated_for_test()
                .with_namespace("/led_test")
                .with_parameter_layers([std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../etc/parameters/base")])
                .build()
                .await
                .unwrap(),
        );
        let (mut control, sdk) = subscribe(context.session()).await.unwrap();
        let sdk = AbortOnDropHandle::new(tokio::spawn(sdk));
        let node = context.create_node("test_input").build().await.unwrap();
        let primary = node
            .publisher::<PrimaryState>("primary_state")
            .qos(QosProfile {
                durability: QosDurability::TransientLocal,
                ..Default::default()
            })
            .build()
            .await
            .unwrap();
        let commands = node
            .publisher::<hardware_interface::LedCommand>("commands/led_command")
            .build()
            .await
            .unwrap();
        let hardware = AbortOnDropHandle::new(tokio::spawn(hardware_interface::run_boxed(
            context.clone(),
            context.session().clone(),
        )));
        // Wait for the real hardware subscriber before the LED handler's initial publication.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                commands
                    .publish(
                        node.clock().now(),
                        &hardware_interface::LedCommand::Set(LedColor { r: 1, g: 2, b: 3 }),
                    )
                    .await
                    .unwrap();
                if tokio::time::timeout(
                    Duration::from_millis(20),
                    control.wait_for(|control| control.led.is_some()),
                )
                .await
                .is_ok()
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let handler = AbortOnDropHandle::new(tokio::spawn(led_handler::run_boxed(context.clone())));
        for (state, color) in [
            (PrimaryState::Initial, LedColor::MAGENTA),
            (PrimaryState::Damping, LedColor::BLUE),
            (PrimaryState::Prepare, LedColor::YELLOW),
            (PrimaryState::Playing, LedColor::GREEN),
            (PrimaryState::Penalized, LedColor::RED),
        ] {
            primary.publish(node.clock().now(), &state).await.unwrap();
            tokio::time::timeout(
                Duration::from_secs(5),
                control.wait_for(|control| control.led == Some(color)),
            )
            .await
            .unwrap()
            .unwrap();
        }
        primary
            .publish(node.clock().now(), &PrimaryState::Stop)
            .await
            .unwrap();
        for color in [LedColor::BLACK, LedColor::RED] {
            tokio::time::timeout(
                Duration::from_secs(2),
                control.wait_for(|control| control.led == Some(color)),
            )
            .await
            .unwrap()
            .unwrap();
        }
        handler.abort();
        let _ = handler.await;
        commands
            .publish(node.clock().now(), &hardware_interface::LedCommand::Stop)
            .await
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(2),
            control.wait_for(|control| control.led.is_none()),
        )
        .await
        .unwrap()
        .unwrap();
        hardware.abort();
        let _ = hardware.await;
        sdk.abort();
        let _ = sdk.await;
        context.shutdown().unwrap();
    }

    fn model() -> MjData<Box<mujoco_rs::prelude::MjModel>> {
        let mut spec =
            MjSpec::from_xml(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/k1_robot.xml")).unwrap();
        spec.world_body_mut()
            .add_geom()
            .with_type(MjtGeomBase::mjGEOM_PLANE)
            .with_size([0.0, 0.0, 0.01]);
        let mut data = MjData::new(Box::new(spec.compile().unwrap()));
        data.forward();
        data
    }

    #[test]
    fn damping_releases_position_targets_and_opposes_joint_velocity() {
        let mut data = model();
        let robot = RobotBinding::new(&data, "").unwrap();
        let mut controller = Controller::default();
        let mut control = Control::default();
        let joint = data
            .model()
            .name_to_id(MjtObjBase::mjOBJ_JOINT, "AAHead_yaw")
            .unwrap();
        let q = data.model().jnt_qposadr()[joint] as usize;
        let v = data.model().jnt_dofadr()[joint] as usize;
        let actuator = data
            .model()
            .name_to_id(MjtObjBase::mjOBJ_ACTUATOR, "AAHead_yaw")
            .unwrap();
        data.qpos_mut()[q] = 0.5;
        control.change_mode(RobotMode::Custom);
        control.command = Some(LowCommand {
            motor_commands: vec![
                booster::MotorCommand {
                    kp: 10.0,
                    ..Default::default()
                };
                22
            ],
            ..Default::default()
        });
        controller.apply(&robot, &mut data, &control);
        assert_eq!(data.ctrl()[actuator], -5.0);
        control.change_mode(RobotMode::Damping);
        controller.apply(&robot, &mut data, &control);
        assert!(data.ctrl().iter().all(|&torque| torque == 0.0));
        for velocity in [-2.0, 2.0] {
            data.qvel_mut()[v] = velocity;
            controller.apply(&robot, &mut data, &control);
            assert!((data.ctrl()[actuator] + velocity).abs() < 1e-6);
        }
        control.change_mode(RobotMode::Custom);
        controller.apply(&robot, &mut data, &control);
        assert_eq!(
            data.ctrl()[actuator],
            -2.0,
            "Custom without a new packet still damps"
        );
    }

    #[test]
    fn prepare_moves_measured_joints_and_uses_simulation_time() {
        let mut data = model();
        let robot = RobotBinding::new(&data, "").unwrap();
        let mut controller = Controller::default();
        let mut control = Control::default();
        let joint = data
            .model()
            .name_to_id(MjtObjBase::mjOBJ_JOINT, "AAHead_yaw")
            .unwrap();
        let q = data.model().jnt_qposadr()[joint] as usize;
        data.qpos_mut()[q] = 0.6;
        data.forward();
        control.change_mode(RobotMode::Prepare);
        controller.apply(&robot, &mut data, &control);
        // Starting from measured positions avoids a position-target discontinuity.
        assert!(data.ctrl().iter().all(|torque| torque.abs() < 1e-5));
        let initial = data.ctrl().to_vec();
        controller.apply(&robot, &mut data, &control);
        assert_eq!(
            data.ctrl(),
            initial,
            "paused time must not advance interpolation"
        );
        while data.time() < 10.0 {
            controller.apply(&robot, &mut data, &control);
            data.step();
        }
        data.forward();
        assert!(
            data.qpos()[2] > 0.5,
            "Prepare should hold the initially upright robot above the floor"
        );
        assert!(
            data.qpos()[3].abs() > 0.98,
            "Prepare should keep the initially upright robot standing"
        );
        let positions = robot.joint_positions(&data);
        assert!(
            positions[0].abs() < 0.05,
            "Prepare must physically move the head toward neutral"
        );
        assert!(
            (positions[3] - PREPARE_POSE[3]).abs() < 0.2,
            "Prepare must move the arm to its readiness pose"
        );
        // A fresh Prepare after another mode must recapture the measured pose,
        // even when the render/physics thread did not see the intermediate mode.
        control.change_mode(RobotMode::Damping);
        control.change_mode(RobotMode::Prepare);
        data.qvel_mut().fill(0.0);
        controller.apply(&robot, &mut data, &control);
        assert!(data.ctrl().iter().all(|torque| torque.abs() < 1e-5));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn prepare_makes_a_fallen_robot_ready_for_the_real_detector() {
        let calibration = tempfile::tempdir().unwrap();
        crate::robotics::write_calibration(calibration.path()).unwrap();
        let context = ContextBuilder::isolated_for_test()
            .with_namespace("/prepare_readiness_test")
            .with_parameter_layers([
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../etc/parameters/base"),
                calibration.path().to_owned(),
            ])
            .build()
            .await
            .unwrap();
        let node = context.create_node("parameters").build().await.unwrap();
        let parameters = node
            .bind_parameter_as::<fall_detection::Parameters>("fall_detection")
            .unwrap();
        let parameters = parameters.snapshot();
        let readiness: Vec<_> = parameters
            .typed()
            .standing_up
            .start_pose
            .into_iter()
            .collect();
        assert_eq!(
            &readiness[..8],
            &PREPARE_POSE[2..10],
            "fall readiness must accept the simulator Prepare arm pose"
        );
        for side in [-1.0, 1.0] {
            let mut data = model();
            data.qpos_mut()[2] = 0.25;
            data.qpos_mut()[3..7].copy_from_slice(&[
                std::f64::consts::FRAC_1_SQRT_2,
                0.0,
                side * std::f64::consts::FRAC_1_SQRT_2,
                0.0,
            ]);
            // Zero arm positions start outside the configured readiness pose.
            data.forward();
            let robot = RobotBinding::new(&data, "").unwrap();
            let mut controller = Controller::default();
            let mut control = Control::default();
            control.change_mode(RobotMode::Prepare);
            let mut detector = fall_detection::Detector::default();
            let mut last = None;
            while data.time() < 6.0 {
                controller.apply(&robot, &mut data, &control);
                data.step();
                data.forward();
                let observation = fall_detection::Observation::from_low_state(
                    &robot.observe(&data).low_state,
                    ros_z::time::Time::from_nanos((data.time() * 1e9).round() as i64),
                )
                .unwrap();
                last = detector
                    .update(observation, false, parameters.typed())
                    .or(last);
            }
            assert_eq!(
                last.unwrap().posture,
                types::fall_detection::Posture::Fallen {
                    is_ready_for_standup: true
                },
                "Prepare must reach the configured readiness pose; observation: {:?}",
                fall_detection::Observation::from_low_state(
                    &robot.observe(&data).low_state,
                    ros_z::time::Time::zero()
                )
                .unwrap()
            );
        }
        context.shutdown().unwrap();
    }
}
