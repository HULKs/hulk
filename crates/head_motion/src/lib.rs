use booster::MotorState;
use color_eyre::Result;
use coordinate_systems::{Ground, Head, LeftCameraPixel, Robot};
use kinematics::joints::head::HeadJoints;
use linear_algebra::{Isometry3, Vector2};
use projection::CameraMatrix;
use ros_z::time::Time;
use types::{
    field_dimensions::GlobalFieldSide, joint_limits::JointLimits, motion_command::HeadMotion,
    motor_command::MotorCommand, time_wrapper::TimeWrapper,
};

use self::{
    head::{HeadController, HeadInputs},
    logging::{FailureKind, HeadMotionLogger},
    look_at::LookAtGeometry,
};

mod head;
mod joint_control;
mod logging;
mod look_at;
mod parameters;
mod patterns;

pub use parameters::Parameters;

pub struct HeadMotionInputs<'a> {
    pub field_width: Option<f32>,
    pub head_to_left_camera_pixel: Option<&'a CameraMatrix<Head, LeftCameraPixel>>,
    pub image_size: Option<Vector2<LeftCameraPixel>>,
    pub ground_to_robot: Option<&'a TimeWrapper<Option<Isometry3<Ground, Robot>>>>,
    pub global_field_side: Option<GlobalFieldSide>,
}

#[derive(Default)]
pub struct HeadMotionState {
    controller: HeadController,
    logger: HeadMotionLogger,
}

impl HeadMotionState {
    pub fn observe(
        &mut self,
        observation: Result<(HeadJoints<MotorState>, Time)>,
        parameters: &Parameters,
        now: Time,
    ) {
        let result = observation
            .and_then(|(head, source_time)| self.controller.observe(head.into(), source_time));
        if let Err(error) = result {
            self.logger.log_error(
                FailureKind::Observation,
                None,
                &error,
                parameters.warning_interval,
                now,
            );
        }
    }

    pub fn command(
        &mut self,
        request: &HeadMotion,
        parameters: &Parameters,
        joint_limits: &JointLimits,
        inputs: HeadMotionInputs<'_>,
        now: Time,
    ) -> HeadJoints<MotorCommand> {
        let geometry = inputs
            .ground_to_robot
            .filter(|ground| {
                ground.time <= now
                    && now.duration_since(ground.time) <= parameters.maximum_ground_pose_age
            })
            .and_then(|ground| ground.inner)
            .and_then(|ground_to_robot| {
                Some(LookAtGeometry {
                    head_to_left_camera_pixel: inputs.head_to_left_camera_pixel?,
                    image_size: inputs.image_size?,
                    ground_to_robot,
                })
            });
        let inputs = HeadInputs {
            parameters,
            joint_limits,
            geometry,
            field_width: inputs.field_width,
            global_field_side: inputs.global_field_side,
        };
        match self.controller.evaluate(request, &inputs, now) {
            Ok(output) => {
                self.logger
                    .log_output(request, &output, parameters.warning_interval, now);
                output.commands
            }
            Err(error) => {
                self.controller.clear_command_history();
                self.logger.log_error(
                    FailureKind::Command,
                    Some(request),
                    &error,
                    parameters.warning_interval,
                    now,
                );
                HeadJoints::fill(MotorCommand::damping())
            }
        }
    }
}
