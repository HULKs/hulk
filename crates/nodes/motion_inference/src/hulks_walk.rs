use std::{collections::VecDeque, f32::consts::TAU, sync::Arc};

use kinematics::joints::Joints;
use types::motor_command::MotorCommand;

use crate::{
    config::{Parameters, Policy},
    inference::WalkCommand,
    observation::SensorFrame,
};

const POLICY_TIMESTEP: f32 = 0.02;
const HISTORY_LENGTH: usize = 10;
const FRAME_SIZE: usize = 73;
pub(crate) const INPUT_SIZE: usize = HISTORY_LENGTH * FRAME_SIZE;
pub(crate) const OUTPUT_SIZE: usize = 21;

pub(crate) struct HulksWalk {
    parameters: Arc<Parameters>,
    history: VecDeque<[f32; FRAME_SIZE]>,
    previous_action: [f32; OUTPUT_SIZE],
    pub(crate) phase: f32,
    pub(crate) frequency: f32,
    has_velocity_command: bool,
}

impl HulksWalk {
    pub(crate) fn new(parameters: Arc<Parameters>) -> Self {
        Self {
            parameters,
            history: VecDeque::with_capacity(HISTORY_LENGTH),
            previous_action: [0.0; OUTPUT_SIZE],
            phase: 0.0,
            frequency: 2.0,
            has_velocity_command: false,
        }
    }

    pub(crate) fn set_previous_action_from_target(&mut self, target: &Joints<f32>) {
        let offset = Policy::Walk.offset(&self.parameters);
        let scale = self.parameters.walk.action_scale;
        for (index, (joint, position)) in target.enumerate().skip(2).enumerate() {
            self.previous_action[index] = (position - offset[joint]) / scale[joint];
        }
    }

    pub(crate) fn set_gait(&mut self, phase: f32, frequency: f32) {
        // Both policies encode full cycles as [cos, sin]; keep their clock continuous.
        self.phase = phase;
        self.frequency = frequency;
        self.previous_action[20] = frequency - 1.5;
    }

    pub(crate) fn observe(&mut self, sensor: &SensorFrame, command: WalkCommand) {
        self.has_velocity_command = command.velocity.x() != 0.0
            || command.velocity.y() != 0.0
            || command.angular_velocity != 0.0;
        let mut frame = [0.0; FRAME_SIZE];
        frame[..3].copy_from_slice(sensor.gyro.inner.as_slice());
        frame[3..6].copy_from_slice(&sensor.gravity());
        for (slot, (position, default)) in frame[6..26].iter_mut().zip(
            sensor
                .position
                .into_iter()
                .zip(Policy::Walk.offset(&self.parameters))
                .skip(2),
        ) {
            *slot = position - default;
        }
        for (slot, velocity) in frame[26..46]
            .iter_mut()
            .zip(sensor.velocity.into_iter().skip(2))
        {
            *slot = velocity;
        }
        frame[46..67].copy_from_slice(&self.previous_action);
        frame[67..70].copy_from_slice(&[
            command.velocity.x(),
            command.velocity.y(),
            command.angular_velocity,
        ]);
        if self.has_velocity_command {
            frame[70..72].copy_from_slice(&[(TAU * self.phase).cos(), (TAU * self.phase).sin()]);
        }
        frame[72] = self.frequency;
        if self.history.is_empty() {
            self.history.resize(HISTORY_LENGTH, frame);
            if self.has_velocity_command {
                // Repeat the initial sensor frame, but backfill the gait clock oldest first.
                for (time, frame) in self.history.iter_mut().enumerate() {
                    let age = (HISTORY_LENGTH - 1 - time) as f32 * POLICY_TIMESTEP;
                    let phase = (self.phase - age * self.frequency).rem_euclid(1.0);
                    frame[70..72].copy_from_slice(&[(TAU * phase).cos(), (TAU * phase).sin()]);
                }
            }
        } else {
            self.history.pop_front();
            self.history.push_back(frame);
        }
    }

    pub(crate) fn to_tensor(&self) -> [f32; INPUT_SIZE] {
        let mut tensor = [0.0; INPUT_SIZE];
        for (start, width) in [
            (0, 3),
            (3, 3),
            (6, 20),
            (26, 20),
            (46, 21),
            (67, 3),
            (70, 2),
            (72, 1),
        ] {
            for (time, frame) in self.history.iter().enumerate() {
                let output_start = start * HISTORY_LENGTH + time * width;
                tensor[output_start..output_start + width]
                    .copy_from_slice(&frame[start..start + width]);
            }
        }
        tensor
    }

    pub(crate) fn decode(&mut self, actions: &[f32; OUTPUT_SIZE]) -> Joints<MotorCommand> {
        self.previous_action = *actions;
        self.frequency = 1.5 + actions[20].clamp(-0.5, 0.5);
        self.phase = if self.has_velocity_command {
            (self.phase + POLICY_TIMESTEP * self.frequency).rem_euclid(1.0)
        } else {
            0.0
        };
        // The generic inference core uses Joints; the service strips these head
        // placeholders and motion supplies the independent head controller output.
        let offset = Policy::Walk.offset(&self.parameters);
        let scale = self.parameters.walk.action_scale;
        let (kp, kd) = Policy::Walk.gains(&self.parameters);
        std::iter::repeat_with(MotorCommand::damping)
            .take(2)
            .chain(
                offset
                    .enumerate()
                    .skip(2)
                    .enumerate()
                    .map(|(index, (joint, position))| MotorCommand {
                        position: position + scale[joint] * actions[index],
                        kp: kp[joint],
                        kd: kd[joint],
                        ..MotorCommand::zeros()
                    }),
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        GetUpParameters, KickParameters, LocomotionParameters, ObservationParameters,
        PolicyParameters, TimingParameters, WalkParameters,
    };

    fn walk() -> HulksWalk {
        HulksWalk::new(Arc::new(Parameters {
            neural_networks_folder: Default::default(),
            inference_threads: 1,
            policies: [(
                Policy::Walk,
                PolicyParameters {
                    model_file: String::new(),
                    offset: Joints::fill(0.0),
                    kp: Joints::fill(0.0),
                    kd: Joints::fill(0.0),
                    action_limit: 1.0,
                },
            )]
            .into(),
            timing: TimingParameters {
                sensor_period: Default::default(),
                sensor_timeout: Default::default(),
                policy_state_max_age: Default::default(),
            },
            observation: ObservationParameters {
                maximum_velocity_sample_gap_frames: 1.0,
                maximum_walking_velocity_change_degrees: 1.0,
                joint_velocity_scale: 1.0,
            },
            locomotion: LocomotionParameters {
                base_frequency: 1.5,
                initial_frequency_offset: 0.0,
                frequency_offset_limit: 0.5,
            },
            walk: WalkParameters {
                action_scale: Joints::fill(1.0),
            },
            kick: KickParameters {
                speed_limits: [0.0; 2],
                soft_speed_limits: [0.0; 2],
                ball_position_limit: 0.0,
                ball_velocity_limit: 0.0,
                ball_jump_distance: 0.0,
                ball_position_scale: 0.0,
                ball_velocity_scale: 0.0,
                target_speed_scale: 0.0,
                shift_direction_degrees: [0.0; 2],
                shift_foot_distance: [0.0; 2],
                shift_ball_distance: [0.0; 2],
                shift_distance: 0.0,
            },
            get_up: GetUpParameters {
                front_duration_seconds: 1.0,
                back_duration_seconds: 1.0,
                progress_rate: 1.0,
            },
        }))
    }

    fn sensor() -> SensorFrame {
        SensorFrame {
            timestamp: Default::default(),
            position: Joints::fill(0.3),
            velocity: Joints::fill(0.4),
            orientation: Default::default(),
            gyro: linear_algebra::Vector3::zeros(),
            last_commanded_position: Joints::fill(0.0),
        }
    }

    fn moving() -> WalkCommand {
        WalkCommand {
            angular_velocity: 0.1,
            ..WalkCommand::stand()
        }
    }

    #[test]
    fn initial_history_backfills_phase_oldest_first() {
        for (end_phase, frequency) in [(0.0, 2.0), (0.03, 1.5)] {
            let mut walk = walk();
            walk.set_gait(end_phase, frequency);
            walk.observe(&sensor(), moving());
            let tensor = walk.to_tensor();
            for (time, frame) in walk.history.iter().enumerate() {
                let expected = TAU * (end_phase - (9 - time) as f32 * 0.02 * frequency);
                assert!((frame[70] - expected.cos()).abs() < 1e-6);
                assert!((frame[71] - expected.sin()).abs() < 1e-6);
                assert_eq!(&tensor[700 + time * 2..702 + time * 2], &frame[70..72]);
                assert_eq!(&frame[..70], &walk.history[9][..70]);
                assert_eq!(frame[72], frequency);
            }
            assert_eq!(walk.phase, end_phase);
        }
    }

    #[test]
    fn standing_history_keeps_zero_phase_encoding() {
        let mut walk = walk();
        walk.set_gait(0.3, 1.5);
        walk.observe(&sensor(), WalkCommand::stand());
        for frame in &walk.history {
            assert_eq!(&frame[70..72], &[0.0, 0.0]);
            assert_eq!(frame, &walk.history[0]);
        }
        walk.decode(&[0.0; OUTPUT_SIZE]);
        assert_eq!(walk.phase, 0.0);
    }

    #[test]
    fn existing_history_rolls_without_backfilling() {
        for initial_command in [moving(), WalkCommand::stand()] {
            let mut walk = walk();
            let mut sensor = sensor();
            walk.observe(&sensor, initial_command);
            let history = walk.history.clone();
            walk.decode(&[0.0; OUTPUT_SIZE]);
            let expected_phase = if initial_command.angular_velocity == 0.0 {
                0.0
            } else {
                0.03
            };
            assert!((walk.phase - expected_phase).abs() < 1e-6);
            sensor.velocity = Joints::fill(0.8);
            walk.observe(&sensor, moving());
            assert_eq!(walk.history.len(), HISTORY_LENGTH);
            for (actual, previous) in walk.history.iter().take(9).zip(history.iter().skip(1)) {
                assert_eq!(actual, previous);
            }
            let newest = walk.history.back().unwrap();
            assert_eq!(&newest[26..46], &[0.8; 20]);
            assert!((newest[70] - (TAU * expected_phase).cos()).abs() < 1e-6);
            assert!((newest[71] - (TAU * expected_phase).sin()).abs() < 1e-6);
        }
    }
}
