use std::{collections::VecDeque, f32::consts::TAU};

use kinematics::joints::Joints;
use types::motor_command::MotorCommand;

use crate::{inference::WalkCommand, observation::SensorFrame};

const HISTORY_LENGTH: usize = 10;
const FRAME_SIZE: usize = 73;
pub(crate) const INPUT_SIZE: usize = HISTORY_LENGTH * FRAME_SIZE;
pub(crate) const OUTPUT_SIZE: usize = 21;

// Serial K1 HOME_KEYFRAME and 0.25 * effort_limit / stiffness from training.
const DEFAULT_POSITION: [f32; 22] = [
    0.0, 0.0, 0.0, -1.4, 0.0, -0.4, 0.0, 1.4, 0.0, 0.4, -0.4, 0.0, 0.0, 0.8, -0.4, 0.0, -0.4, 0.0,
    0.0, 0.8, -0.4, 0.0,
];
const ACTION_SCALE: [f32; 22] = [
    0.15, 0.15, 0.35, 0.35, 0.35, 0.35, 0.35, 0.35, 0.35, 0.35, 0.1875, 0.15625, 0.1196875,
    0.21875, 0.1915, 0.1915, 0.1875, 0.15625, 0.1196875, 0.21875, 0.1915, 0.1915,
];
const KP: [f32; 22] = [
    10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 80.0, 80.0, 80.0, 80.0, 50.0, 50.0,
    80.0, 80.0, 80.0, 80.0, 50.0, 50.0,
];
const KD: [f32; 22] = [
    1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 4.0, 4.0, 4.0, 4.0, 2.0, 2.0, 4.0, 4.0, 4.0,
    4.0, 2.0, 2.0,
];

// Contract of k1_velocity_symmetric_muon/2026-11-01_11-57-38:
// the 20 body joints retain the original serial pose/scales/gains; head is excluded.
pub(crate) struct HulksWalk {
    history: VecDeque<[f32; FRAME_SIZE]>,
    previous_action: [f32; OUTPUT_SIZE],
    pub(crate) phase: f32,
    pub(crate) frequency: f32,
    moving: bool,
}

impl HulksWalk {
    pub(crate) fn new() -> Self {
        Self {
            history: VecDeque::with_capacity(HISTORY_LENGTH),
            previous_action: [0.0; OUTPUT_SIZE],
            phase: 0.0,
            frequency: 2.0,
            moving: false,
        }
    }

    pub(crate) fn set_previous_target(&mut self, target: &Joints<f32>) {
        for (index, position) in target.into_iter().skip(2).enumerate() {
            self.previous_action[index] =
                (position - DEFAULT_POSITION[index + 2]) / ACTION_SCALE[index + 2];
        }
    }

    pub(crate) fn set_gait(&mut self, phase: f32, frequency: f32) {
        // Both policies encode full cycles as [cos, sin]; keep their clock continuous.
        self.phase = phase;
        self.frequency = frequency;
        self.previous_action[20] = frequency - 1.5;
    }

    pub(crate) fn observe(&mut self, sensor: &SensorFrame, command: WalkCommand) {
        self.moving = command.velocity.x() != 0.0
            || command.velocity.y() != 0.0
            || command.angular_velocity != 0.0;
        let mut frame = [0.0; FRAME_SIZE];
        frame[..3].copy_from_slice(sensor.gyro.inner.as_slice());
        frame[3..6].copy_from_slice(&sensor.gravity());
        for (slot, (position, default)) in frame[6..26]
            .iter_mut()
            .zip(sensor.position.into_iter().zip(DEFAULT_POSITION).skip(2))
        {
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
        if self.moving {
            frame[70..72].copy_from_slice(&[(TAU * self.phase).cos(), (TAU * self.phase).sin()]);
        }
        frame[72] = self.frequency;
        if self.history.is_empty() {
            self.history.resize(HISTORY_LENGTH, frame);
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
        // Match GaitFrequencyAction.process_actions: replace the offset, then advance
        // exactly once per policy action (not on sensor updates or cached reads).
        self.frequency = 1.5 + actions[20].clamp(-0.5, 0.5);
        self.phase = if self.moving {
            (self.phase + 0.02 * self.frequency).rem_euclid(1.0)
        } else {
            0.0
        };
        // The generic inference core uses Joints; the service strips these head
        // placeholders and motion supplies the independent head controller output.
        std::iter::repeat_with(MotorCommand::damping)
            .take(2)
            .chain((2..22).map(|joint| MotorCommand {
                position: DEFAULT_POSITION[joint] + ACTION_SCALE[joint] * actions[joint - 2],
                kp: KP[joint],
                kd: KD[joint],
                ..MotorCommand::zeros()
            }))
            .collect()
    }
}
