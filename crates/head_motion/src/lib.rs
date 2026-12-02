use booster::MotorState;
use color_eyre::Result;
use coordinate_systems::{Ground, Robot};
use kinematics::joints::head::HeadJoints;
use linear_algebra::Isometry3;
use projection::camera_matrix::CameraMatrix;
use ros_z::{
    cache::Cache,
    node::Node,
    qos::{QosDurability, QosProfile},
    time::Time,
};
use types::{
    field_dimensions::FieldDimensions, filtered_game_controller_state::FilteredGameControllerState,
    joint_limits::JointLimits, motion_command::HeadMotion, motor_command::MotorCommand,
    time_wrapper::TimeWrapper,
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

pub struct HeadMotionState {
    controller: HeadController,
    logger: HeadMotionLogger,
    field_dimensions: Cache<FieldDimensions>,
    camera_matrix: Cache<TimeWrapper<CameraMatrix>>,
    ground_to_robot: Cache<TimeWrapper<Option<Isometry3<Ground, Robot>>>>,
    game_controller_state: Cache<FilteredGameControllerState>,
}

impl HeadMotionState {
    pub async fn new(node: &Node) -> Result<Self> {
        let field_dimensions = node
            .subscriber::<FieldDimensions>("field_dimensions")
            .qos(QosProfile {
                durability: QosDurability::TransientLocal,
                ..Default::default()
            })
            .cache(1)
            .build()
            .await?;
        let camera_matrix = node
            .subscriber::<TimeWrapper<CameraMatrix>>("camera_matrix")
            .cache(1)
            .with_stamp(|wrapper: &TimeWrapper<CameraMatrix>| wrapper.time)
            .build()
            .await?;
        let ground_to_robot = node
            .subscriber::<TimeWrapper<Option<Isometry3<Ground, Robot>>>>("ground_to_robot")
            .cache(1)
            .with_stamp(|wrapper: &TimeWrapper<Option<Isometry3<Ground, Robot>>>| wrapper.time)
            .build()
            .await?;
        let game_controller_state = node
            .subscriber::<FilteredGameControllerState>("filtered_game_controller_state")
            .cache(1)
            .build()
            .await?;

        Ok(Self {
            controller: HeadController::default(),
            logger: HeadMotionLogger::default(),
            field_dimensions,
            camera_matrix,
            ground_to_robot,
            game_controller_state,
        })
    }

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
        now: Time,
    ) -> HeadJoints<MotorCommand> {
        let geometry = self
            .ground_to_robot
            .get_latest()
            .filter(|ground| {
                ground.time <= now
                    && now.duration_since(ground.time) <= parameters.maximum_ground_pose_age
            })
            .and_then(|ground| ground.inner)
            .zip(self.camera_matrix.get_latest())
            .map(|(ground_to_robot, camera)| LookAtGeometry {
                camera_matrix: camera.inner.clone(),
                ground_to_robot,
            });
        let inputs = HeadInputs {
            parameters,
            joint_limits,
            geometry,
            field_width: self.field_dimensions.get_latest().map(|field| field.width),
            global_field_side: self
                .game_controller_state
                .get_latest()
                .map(|game| game.global_field_side),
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
