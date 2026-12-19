use std::sync::Arc;
use std::{boxed::Box, future::Future, pin::Pin};

use color_eyre::Result;

use booster::{JointsMotorState, MotorState};
use kinematics::{
    forward::compute_robot_kinematics, joints::Joints, robot_kinematics::RobotKinematics,
};
use ros_z::prelude::*;
use ros_z_streams::CreateAnnouncingPublisher;

pub fn run_boxed(ctx: Arc<Context>) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
    Box::pin(run(ctx))
}

async fn run(ctx: Arc<Context>) -> Result<()> {
    let node = ctx.create_node("kinematics_provider").build().await?;
    let serial_motor_states_sub = node
        .subscriber::<Joints<MotorState>>("inputs/serial_motor_states")
        .build()
        .await?;
    let robot_kinematics_pub = node
        .announcing_publisher::<RobotKinematics>("robot_kinematics")
        .await?;

    loop {
        let serial_motor_states = serial_motor_states_sub.recv_with_metadata().await?;
        let pending = robot_kinematics_pub
            .announce(serial_motor_states.source_time)
            .await?;

        let measured_positions = serial_motor_states.positions();
        let robot_kinematics = compute_robot_kinematics(&measured_positions);

        pending.publish(&robot_kinematics).await?;
    }
}
