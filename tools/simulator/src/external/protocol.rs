use booster::{LedColor, LowCommand, LowState, MotorCommand, RobotMode};
use color_eyre::eyre::{Result, ensure};
use coordinate_systems::Robot;
use linear_algebra::Vector3;

use super::wire;
use crate::{
    FieldConfiguration, RobotId,
    robot_io::{JOINTS, RobotBinding},
    simulated_sdk::Control,
};

pub(super) const STEP_NS: u64 = 2_000_000;

pub(super) fn setup(id: RobotId, field: &FieldConfiguration) -> wire::Setup {
    let d = field.dimensions;
    wire::Setup {
        version: 1,
        team: id.team.wire_number().into(),
        player: id.number.into(),
        step_ns: STEP_NS,
        // Strip the MJCF ordering prefixes AAHead, ALeft and ARight.
        joint_names: JOINTS
            .iter()
            .map(|name| name.trim_start_matches('A').to_ascii_lowercase())
            .collect(),
        field: Some(wire::Field {
            length: d.length,
            width: d.width,
            line_width: d.line_width,
            goal_inner_width: d.goal_inner_width,
            goal_height: field.goal_height,
            goal_depth: d.goal_depth,
            goal_post_diameter: d.goal_post_diameter,
            goal_box_area_length: d.goal_box_area_length,
            goal_box_area_width: d.goal_box_area_width,
            penalty_area_length: d.penalty_area_length,
            penalty_area_width: d.penalty_area_width,
            penalty_marker_distance: d.penalty_marker_distance,
            penalty_marker_size: d.penalty_marker_size,
            center_circle_diameter: d.center_circle_diameter,
            corner_arc_radius: d.corner_arc_radius,
            border_strip_width: d.border_strip_width,
            ball_radius: d.ball_radius,
        }),
        walk_in: (0..crate::setup::MAX_PLAYERS)
            .map(|index| {
                let pose = crate::team::spawn_pose(&d, index);
                let front = pose.rotation * bevy::math::Vec3::X;
                wire::Pose2 {
                    x: pose.translation.x,
                    y: -pose.translation.z,
                    yaw: (-front.z).atan2(front.x),
                }
            })
            .collect(),
        players_per_team: 0,
        world_available: false,
        match_available: false,
        camera_available: false,
    }
}

fn vector(v: Vector3<Robot>) -> wire::Vector3 {
    wire::Vector3 {
        x: v.x(),
        y: v.y(),
        z: v.z(),
    }
}

pub(super) fn sensors(
    low: LowState,
    time_ns: u64,
    mode: RobotMode,
    buttons: Vec<wire::ButtonEvent>,
) -> wire::Sensors {
    let imu = low.imu_state;
    wire::Sensors {
        time_ns,
        mode: mode.into(),
        joints: low
            .motor_state_serial
            .into_iter()
            .map(|joint| wire::JointState {
                q: joint.position,
                dq: joint.velocity,
                ddq: joint.acceleration,
                tau_est: joint.torque,
            })
            .collect(),
        imu: Some(wire::Imu {
            rpy: Some(vector(imu.roll_pitch_yaw)),
            gyro: Some(vector(imu.angular_velocity)),
            acc: Some(vector(imu.linear_acceleration)),
        }),
        buttons,
        r#match: None,
        world: None,
        camera: None,
    }
}

pub(super) fn control(output: wire::Actuators) -> Result<Control> {
    ensure!(
        output.r#match.is_none(),
        "match output unavailable in motion test"
    );
    let mode = wire::Mode::try_from(output.mode)?;
    let command = if mode == wire::Mode::Custom {
        ensure!(
            output.joints.len() == JOINTS.len(),
            "expected 22 motor commands"
        );
        let command = LowCommand {
            motor_commands: output
                .joints
                .into_iter()
                .map(|j| MotorCommand {
                    position: j.q,
                    velocity: j.dq,
                    torque: j.tau,
                    kp: j.kp,
                    kd: j.kd,
                    weight: 1.0,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        RobotBinding::validate_command(&command)?;
        Some(command)
    } else {
        ensure!(output.joints.is_empty(), "joints require Custom mode");
        None
    };
    let mut control = Control::default();
    control.mode = match mode {
        wire::Mode::Damping => RobotMode::Damping,
        wire::Mode::Prepare => RobotMode::Prepare,
        wire::Mode::Custom => RobotMode::Custom,
    };
    control.command = command;
    if let Some(rgb) = output.led_rgb {
        let [high, r, g, b] = rgb.to_be_bytes();
        ensure!(high == 0, "invalid RGB value");
        control.led = Some(LedColor { r, g, b });
    }
    Ok(control)
}
