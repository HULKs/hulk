use std::{collections::HashMap, path::Path, sync::Arc};

use color_eyre::eyre::{Result, WrapErr, ensure};
use serde::{Deserialize, Serialize};

use coordinate_systems::Ground;
use kinematics::joints::Joints;
use linear_algebra::Vector2;
use ros_z::time::Time;
use types::{
    joint_limits::JointLimits, motor_command::MotorCommand,
    walking_velocity_limits::WalkingVelocityLimits,
};

use crate::{
    config::{Parameters, Policy},
    get_up::{GetUp, observation::Observation as GetUpObservation},
    hulks_walk::HulksWalk,
    locomotion::{KickRequest, Locomotion, kick},
    network::Network,
    observation::{SensorFrame, VelocityEstimator},
    trace::{Event, Trace},
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ros_z::Message)]
pub struct KickCommand {
    pub soft: bool,
    pub request: KickRequest,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ros_z::Message)]
pub struct WalkCommand {
    pub velocity: Vector2<Ground>,
    pub angular_velocity: f32,
}

impl WalkCommand {
    pub fn stand() -> Self {
        Self {
            velocity: Vector2::zeros(),
            angular_velocity: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ros_z::Message)]
#[serde(deny_unknown_fields)]
pub struct GetUpCommand {}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ros_z::Message)]
pub enum InferenceCommand {
    Walk(WalkCommand),
    Kick(KickCommand),
    GetUp(GetUpCommand),
}

impl InferenceCommand {
    pub fn policy(self) -> Policy {
        match self {
            Self::Walk(_) => Policy::Walk,
            Self::Kick(KickCommand { soft: true, .. }) => Policy::SoftKick,
            Self::Kick(KickCommand { soft: false, .. }) => Policy::Kick,
            Self::GetUp(_) => Policy::GetUp,
        }
    }

    fn validate(self, limits: WalkingVelocityLimits) -> Result<()> {
        match self {
            Self::Walk(WalkCommand {
                velocity,
                angular_velocity,
            }) => {
                ensure!(
                    velocity.inner.iter().all(|v| v.is_finite()) && angular_velocity.is_finite(),
                    "non-finite walking command"
                );
                ensure!(
                    (limits.forward_velocity_limits[0]..=limits.forward_velocity_limits[1])
                        .contains(&velocity.x())
                        && velocity.y().abs() <= limits.lateral_velocity_limit
                        && angular_velocity.abs() <= limits.angular_velocity_limit,
                    "walking command outside trained envelope"
                );
            }
            Self::Kick(KickCommand { request, .. }) => {
                ensure!(request.is_finite(), "invalid kick request")
            }
            _ => {}
        }
        Ok(())
    }
}

pub struct Inference {
    parameters: Arc<Parameters>,
    networks: HashMap<Policy, Network>,
    active: Option<Execution>,
    velocity: VelocityEstimator,
    previous_update: Option<Time>,
}

impl Inference {
    pub fn new(root: &Path, policies: &[Policy], parameters: Arc<Parameters>) -> Result<Self> {
        parameters.validate()?;
        ensure!(!policies.is_empty(), "no policies requested");
        let mut networks = HashMap::new();
        for &policy in policies {
            if let std::collections::hash_map::Entry::Vacant(entry) = networks.entry(policy) {
                entry.insert(Network::load(root, policy, &parameters)?);
            }
        }
        Ok(Self {
            parameters,
            networks,
            active: None,
            velocity: VelocityEstimator::default(),
            previous_update: None,
        })
    }

    pub(crate) fn reset(&mut self) {
        self.active = None;
        self.previous_update = None;
        self.velocity = VelocityEstimator::default();
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn execute_request(
        &mut self,
        now: Time,
        sensor: &SensorFrame,
        request: InferenceCommand,
        velocity: VelocityEstimator,
        joints: &JointLimits,
        walking_velocity_limits: WalkingVelocityLimits,
        trace: &Trace,
    ) -> Result<Box<Joints<MotorCommand>>> {
        self.validate_update(sensor, request, walking_velocity_limits)?;
        self.velocity = velocity;
        // Walk already advanced after its last action; kick advances by elapsed time.
        // Advance the outgoing policy before switching so neither interval is counted twice.
        let standing = self.advance_gait(now, request);
        self.activate(now, sensor, request.policy(), joints);
        self.infer(now, sensor, request, standing, joints, trace)
    }

    fn validate_update(
        &self,
        sensor: &SensorFrame,
        request: InferenceCommand,
        walking_velocity_limits: WalkingVelocityLimits,
    ) -> Result<()> {
        sensor.validate()?;
        request.validate(walking_velocity_limits)?;
        let policy = request.policy();
        ensure!(
            self.networks.contains_key(&policy),
            "{policy:?} was not initialized"
        );
        Ok(())
    }

    fn activate(&mut self, now: Time, sensor: &SensorFrame, policy: Policy, joints: &JointLimits) {
        if let Some(active) = &mut self.active {
            if active.policy == policy {
                return;
            }
            if active.policy.is_locomotion() && policy.is_locomotion() {
                if policy == Policy::Walk {
                    if let State::Locomotion { walk, .. } = &mut active.state {
                        walk.set_previous_target(&sensor.last_commanded_position);
                    }
                }
                active.policy = policy;
                return;
            }
        }
        self.active = Some(Execution::new(
            policy,
            sensor,
            now,
            self.parameters.clone(),
            joints,
        ));
        self.previous_update = Some(now);
    }

    fn advance_gait(&mut self, now: Time, request: InferenceCommand) -> bool {
        // Only exact zero requests standing; tiny nonzero commands must retain gait phase.
        let standing = matches!(
            request,
            InferenceCommand::Walk(WalkCommand { velocity, angular_velocity })
                if velocity.x() == 0.0 && velocity.y() == 0.0 && angular_velocity == 0.0
        );
        let elapsed = self
            .previous_update
            .map_or(0.0, |last| now.duration_since(last).as_secs_f32());
        if let Some(active) = &mut self.active {
            active.advance(elapsed, standing);
        }
        self.previous_update = Some(now);
        standing
    }

    fn infer(
        &mut self,
        now: Time,
        sensor: &SensorFrame,
        request: InferenceCommand,
        standing: bool,
        joints: &JointLimits,
        trace: &Trace,
    ) -> Result<Box<Joints<MotorCommand>>> {
        let active = self
            .active
            .as_mut()
            .expect("policy activated before inference");
        let policy = active.policy;
        let observation =
            active.prepare_input(now, sensor, &self.velocity, request, standing, joints);
        trace.record_lazy(|| Event::Input {
            policy,
            shape: vec![1, observation.len() as i64],
            values: observation.clone(),
            sources: trace.inputs().cloned(),
            inference_time: now,
            previous_request: active.previous_request.clone(),
        });
        let raw_output = self
            .networks
            .get_mut(&policy)
            .expect("policy validated before activation")
            .run_with_output_observer(&observation, |shape, values| {
                trace.record_lazy(|| Event::Output {
                    policy,
                    shape: shape.to_vec(),
                    values: values.to_vec(),
                });
            })?;
        let mut commands = active.decode(sensor, &raw_output)?;
        ensure!(joints_are_finite(&commands), "non-finite decoded joints");
        for (joint, [minimum, maximum]) in joints.position.enumerate() {
            commands[joint].position = commands[joint].position.clamp(minimum, maximum);
        }
        active.previous_request = trace.request_id().cloned();
        Ok(Box::new(commands))
    }
}

enum State {
    Locomotion { walk: HulksWalk, kick: Locomotion },
    GetUp(GetUp),
}

struct Execution {
    policy: Policy,
    state: State,
    previous_request: Option<ros_z::service::RequestId>,
}

impl Execution {
    fn new(
        policy: Policy,
        sensor: &SensorFrame,
        now: Time,
        parameters: Arc<Parameters>,
        joints: &JointLimits,
    ) -> Self {
        let state = match policy {
            Policy::Walk | Policy::Kick | Policy::SoftKick => State::Locomotion {
                walk: HulksWalk::new(),
                kick: Locomotion::new(sensor, parameters, joints),
            },
            Policy::GetUp => State::GetUp(GetUp::new(sensor, now, parameters)),
        };
        Self {
            policy,
            state,
            previous_request: None,
        }
    }

    fn advance(&mut self, seconds: f32, standing: bool) {
        if let State::Locomotion { walk, kick } = &mut self.state {
            if self.policy != Policy::Walk {
                kick.advance(seconds, standing);
                walk.set_gait(
                    kick.phase,
                    kick.parameters.locomotion.base_frequency + kick.frequency_offset,
                );
            }
        }
    }

    fn prepare_input(
        &mut self,
        now: Time,
        sensor: &SensorFrame,
        velocity: &VelocityEstimator,
        request: InferenceCommand,
        standing: bool,
        joints: &JointLimits,
    ) -> Vec<f32> {
        match &mut self.state {
            State::Locomotion { walk, kick } => {
                kick.previous_target = sensor.last_commanded_position;
                match request {
                    InferenceCommand::Walk(command) => {
                        kick.record_walk_sample(sensor, joints);
                        walk.observe(sensor, command);
                        walk.to_tensor().to_vec()
                    }
                    InferenceCommand::Kick(KickCommand { soft, request }) => {
                        // No walking velocity is requested while kicking. Keep recent sensor
                        // history and re-encode actual targets, not the kick policy's actions.
                        walk.set_previous_target(&sensor.last_commanded_position);
                        walk.set_gait(
                            kick.phase,
                            kick.parameters.locomotion.base_frequency + kick.frequency_offset,
                        );
                        walk.observe(sensor, WalkCommand::stand());
                        let ball_positions = kick.record_kick_sample(sensor, request, joints);
                        kick::Observation::new(
                            kick,
                            sensor,
                            &velocity.walking,
                            standing,
                            request,
                            soft,
                            ball_positions,
                            joints,
                        )
                        .to_tensor()
                        .to_vec()
                    }
                    _ => unreachable!("locomotion execution requires a locomotion command"),
                }
            }
            State::GetUp(state) => {
                GetUpObservation::new(state, sensor, &velocity.get_up, now, joints)
                    .to_tensor()
                    .to_vec()
            }
        }
    }

    fn decode(&mut self, sensor: &SensorFrame, actions: &[f32]) -> Result<Joints<MotorCommand>> {
        Ok(match &mut self.state {
            State::Locomotion { walk, kick } => {
                if self.policy == Policy::Walk {
                    let commands = walk.decode(
                        actions
                            .try_into()
                            .wrap_err("invalid walking action count")?,
                    );
                    kick.phase = walk.phase;
                    kick.frequency_offset =
                        walk.frequency - kick.parameters.locomotion.base_frequency;
                    commands
                } else {
                    kick.decode(
                        self.policy,
                        actions
                            .try_into()
                            .wrap_err("invalid locomotion action count")?,
                        sensor,
                    )
                }
            }
            State::GetUp(state) => {
                state.decode(actions.try_into().wrap_err("invalid get-up action count")?)
            }
        })
    }
}

pub fn position_targets(
    position: Joints<f32>,
    kp: Joints<f32>,
    kd: Joints<f32>,
) -> Joints<MotorCommand> {
    position
        .enumerate()
        .map(|(joint, position)| MotorCommand {
            position,
            kp: kp[joint],
            kd: kd[joint],
            ..MotorCommand::zeros()
        })
        .collect()
}

pub fn joints_are_finite(joints: &Joints<MotorCommand>) -> bool {
    joints
        .into_iter()
        .flat_map(|joint| {
            [
                joint.position,
                joint.velocity,
                joint.torque,
                joint.kp,
                joint.kd,
            ]
        })
        .all(f32::is_finite)
}
