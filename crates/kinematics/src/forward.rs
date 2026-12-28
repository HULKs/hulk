use std::f32::consts::FRAC_PI_2;

use coordinate_systems::{
    Camera, Head, LeftAnkle, LeftFoot, LeftForearm, LeftHip, LeftInnerShoulder, LeftOuterShoulder,
    LeftPelvis, LeftSole, LeftThigh, LeftTibia, LeftUpperArm, Neck, RightAnkle, RightFoot,
    RightForearm, RightHip, RightInnerShoulder, RightOuterShoulder, RightPelvis, RightSole,
    RightThigh, RightTibia, RightUpperArm, Robot,
};
use linear_algebra::{Isometry3, Orientation3, Rotation3, Vector3};

use crate::{
    joints::{Joints, arm::ArmJoints, head::HeadJoints, leg::LegJoints},
    robot_dimensions::RobotDimensions,
    robot_kinematics::{
        RobotHeadKinematics, RobotKinematics, RobotLeftArmKinematics, RobotLeftLegKinematics,
        RobotRightArmKinematics, RobotRightLegKinematics, RobotTorsoKinematics,
    },
};

pub fn compute_robot_kinematics(angles: &Joints) -> RobotKinematics {
    let neck_to_robot = neck_to_robot(&angles.head);
    RobotKinematics {
        head: RobotHeadKinematics {
            neck_to_robot,
            head_to_robot: neck_to_robot * head_to_neck(&angles.head),
        },
        torso: RobotTorsoKinematics {
            torso_to_robot: Isometry3::from(RobotDimensions::ROBOT_TO_TORSO),
        },
        left_arm: left_arm_kinematics(&angles.left_arm),
        right_arm: right_arm_kinematics(&angles.right_arm),
        left_leg: left_leg_kinematics(&angles.left_leg),
        right_leg: right_leg_kinematics(&angles.right_leg),
    }
}

pub fn neck_to_robot(angles: &HeadJoints<f32>) -> Isometry3<Neck, Robot> {
    Isometry3::from_parts(
        RobotDimensions::ROBOT_TO_NECK,
        Orientation3::new(Vector3::z_axis() * angles.yaw),
    )
}

pub fn head_to_neck(angles: &HeadJoints<f32>) -> Isometry3<Head, Neck> {
    Isometry3::from_parts(
        RobotDimensions::NECK_TO_HEAD,
        Orientation3::new(Vector3::y_axis() * angles.pitch),
    )
}

pub fn head_to_robot(angles: &HeadJoints<f32>) -> Isometry3<Head, Robot> {
    neck_to_robot(angles) * head_to_neck(angles)
}

/// Camera optical frame: X right, Y down, Z forward. Mounting pitch is in radians;
/// positive pitch raises the viewing direction. Calibration is applied separately.
pub fn head_to_camera(camera_pitch: f32) -> Isometry3<Head, Camera> {
    Rotation3::<Camera, Camera>::new(Vector3::x_axis() * -camera_pitch)
        * Rotation3::<Head, Camera>::from_euler_angles(FRAC_PI_2, -FRAC_PI_2, 0.0)
        * Isometry3::<Head, Head>::from(-RobotDimensions::HEAD_TO_CAMERA)
}

// left arm
fn left_arm_kinematics(angles: &ArmJoints<f32>) -> RobotLeftArmKinematics {
    let inner_shoulder_to_robot = left_inner_shoulder_to_robot(angles);
    let outer_shoulder_to_robot =
        inner_shoulder_to_robot * left_outer_shoulder_to_left_inner_shoulder(angles);
    let upper_arm_to_robot =
        outer_shoulder_to_robot * left_upper_arm_to_left_outer_shoulder(angles);
    RobotLeftArmKinematics {
        inner_shoulder_to_robot,
        outer_shoulder_to_robot,
        upper_arm_to_robot,
        forearm_to_robot: upper_arm_to_robot * left_forearm_to_left_upper_arm(angles),
    }
}

pub fn left_inner_shoulder_to_robot(
    angles: &ArmJoints<f32>,
) -> Isometry3<LeftInnerShoulder, Robot> {
    Isometry3::from_parts(
        RobotDimensions::ROBOT_TO_LEFT_INNER_SHOULDER,
        Orientation3::new(Vector3::y_axis() * angles.shoulder_pitch),
    )
}

pub fn left_outer_shoulder_to_left_inner_shoulder(
    angles: &ArmJoints<f32>,
) -> Isometry3<LeftOuterShoulder, LeftInnerShoulder> {
    Isometry3::from_parts(
        RobotDimensions::LEFT_INNER_SHOULDER_TO_LEFT_OUTER_SHOULDER,
        Orientation3::new(Vector3::x_axis() * angles.shoulder_roll),
    )
}

pub fn left_upper_arm_to_left_outer_shoulder(
    angles: &ArmJoints<f32>,
) -> Isometry3<LeftUpperArm, LeftOuterShoulder> {
    Isometry3::from_parts(
        RobotDimensions::LEFT_OUTER_SHOULDER_TO_LEFT_UPPER_ARM,
        Orientation3::new(Vector3::y_axis() * angles.shoulder_yaw),
    )
}

pub fn left_forearm_to_left_upper_arm(
    angles: &ArmJoints<f32>,
) -> Isometry3<LeftForearm, LeftUpperArm> {
    Isometry3::from_parts(
        RobotDimensions::LEFT_UPPER_ARM_TO_LEFT_FOREARM,
        Orientation3::new(Vector3::z_axis() * angles.elbow),
    )
}

// right arm
fn right_arm_kinematics(angles: &ArmJoints<f32>) -> RobotRightArmKinematics {
    let inner_shoulder_to_robot = right_inner_shoulder_to_robot(angles);
    let outer_shoulder_to_robot =
        inner_shoulder_to_robot * right_outer_shoulder_to_right_inner_shoulder(angles);
    let upper_arm_to_robot =
        outer_shoulder_to_robot * right_upper_arm_to_right_outer_shoulder(angles);
    RobotRightArmKinematics {
        inner_shoulder_to_robot,
        outer_shoulder_to_robot,
        upper_arm_to_robot,
        forearm_to_robot: upper_arm_to_robot * right_forearm_to_right_upper_arm(angles),
    }
}

pub fn right_inner_shoulder_to_robot(
    angles: &ArmJoints<f32>,
) -> Isometry3<RightInnerShoulder, Robot> {
    Isometry3::from_parts(
        RobotDimensions::ROBOT_TO_RIGHT_INNER_SHOULDER,
        Orientation3::new(Vector3::y_axis() * angles.shoulder_pitch),
    )
}

pub fn right_outer_shoulder_to_right_inner_shoulder(
    angles: &ArmJoints<f32>,
) -> Isometry3<RightOuterShoulder, RightInnerShoulder> {
    Isometry3::from_parts(
        RobotDimensions::RIGHT_INNER_SHOULDER_TO_RIGHT_OUTER_SHOULDER,
        Orientation3::new(Vector3::x_axis() * angles.shoulder_roll),
    )
}

pub fn right_upper_arm_to_right_outer_shoulder(
    angles: &ArmJoints<f32>,
) -> Isometry3<RightUpperArm, RightOuterShoulder> {
    Isometry3::from_parts(
        RobotDimensions::RIGHT_OUTER_SHOULDER_TO_RIGHT_UPPER_ARM,
        Orientation3::new(Vector3::y_axis() * angles.shoulder_yaw),
    )
}

pub fn right_forearm_to_right_upper_arm(
    angles: &ArmJoints<f32>,
) -> Isometry3<RightForearm, RightUpperArm> {
    Isometry3::from_parts(
        RobotDimensions::RIGHT_UPPER_ARM_TO_RIGHT_FOREARM,
        Orientation3::new(Vector3::z_axis() * angles.elbow),
    )
}
// left leg
pub fn left_pelvis_to_robot(angles: &LegJoints<f32>) -> Isometry3<LeftPelvis, Robot> {
    Isometry3::from_parts(
        RobotDimensions::ROBOT_TO_LEFT_PELVIS,
        Orientation3::new(Vector3::y_axis() * angles.hip_pitch),
    )
}

pub fn left_hip_to_left_pelvis(angles: &LegJoints<f32>) -> Isometry3<LeftHip, LeftPelvis> {
    Isometry3::from_parts(
        RobotDimensions::LEFT_PELVIS_TO_LEFT_HIP,
        Orientation3::new(Vector3::x_axis() * angles.hip_roll),
    )
}

pub fn left_thigh_to_left_hip(angles: &LegJoints<f32>) -> Isometry3<LeftThigh, LeftHip> {
    Isometry3::from_parts(
        RobotDimensions::LEFT_HIP_TO_LEFT_THIGH,
        Orientation3::new(Vector3::z_axis() * angles.hip_yaw),
    )
}

pub fn left_tibia_to_left_thigh(angles: &LegJoints<f32>) -> Isometry3<LeftTibia, LeftThigh> {
    Isometry3::from_parts(
        RobotDimensions::LEFT_THIGH_TO_LEFT_TIBIA,
        Orientation3::new(Vector3::y_axis() * angles.knee),
    )
}

pub fn left_ankle_to_left_tibia(angles: &LegJoints<f32>) -> Isometry3<LeftAnkle, LeftTibia> {
    Isometry3::from_parts(
        RobotDimensions::LEFT_TIBIA_TO_LEFT_ANKLE,
        Orientation3::new(Vector3::y_axis() * angles.ankle_up),
    )
}

pub fn left_foot_to_left_ankle(angles: &LegJoints<f32>) -> Isometry3<LeftFoot, LeftAnkle> {
    Isometry3::from_axis_angle(Vector3::x_axis() * angles.ankle_down)
}

fn left_leg_kinematics(angles: &LegJoints<f32>) -> RobotLeftLegKinematics {
    let pelvis_to_robot = left_pelvis_to_robot(angles);
    let hip_to_robot = pelvis_to_robot * left_hip_to_left_pelvis(angles);
    let thigh_to_robot = hip_to_robot * left_thigh_to_left_hip(angles);
    let tibia_to_robot = thigh_to_robot * left_tibia_to_left_thigh(angles);
    let ankle_to_robot = tibia_to_robot * left_ankle_to_left_tibia(angles);
    let foot_to_robot = ankle_to_robot * left_foot_to_left_ankle(angles);
    RobotLeftLegKinematics {
        pelvis_to_robot,
        hip_to_robot,
        thigh_to_robot,
        tibia_to_robot,
        ankle_to_robot,
        foot_to_robot,
        sole_to_robot: foot_to_robot * Isometry3::from(RobotDimensions::LEFT_FOOT_TO_LEFT_SOLE),
    }
}

pub fn left_sole_to_robot(angles: &LegJoints<f32>) -> Isometry3<LeftSole, Robot> {
    left_leg_kinematics(angles).sole_to_robot
}

// right leg
pub fn right_pelvis_to_robot(angles: &LegJoints<f32>) -> Isometry3<RightPelvis, Robot> {
    Isometry3::from_parts(
        RobotDimensions::ROBOT_TO_RIGHT_PELVIS,
        Orientation3::new(Vector3::y_axis() * angles.hip_pitch),
    )
}

pub fn right_hip_to_right_pelvis(angles: &LegJoints<f32>) -> Isometry3<RightHip, RightPelvis> {
    Isometry3::from_parts(
        RobotDimensions::RIGHT_PELVIS_TO_RIGHT_HIP,
        Orientation3::new(Vector3::x_axis() * angles.hip_roll),
    )
}

pub fn right_thigh_to_right_hip(angles: &LegJoints<f32>) -> Isometry3<RightThigh, RightHip> {
    Isometry3::from_parts(
        RobotDimensions::RIGHT_HIP_TO_RIGHT_THIGH,
        Orientation3::new(Vector3::z_axis() * angles.hip_yaw),
    )
}

pub fn right_tibia_to_right_thigh(angles: &LegJoints<f32>) -> Isometry3<RightTibia, RightThigh> {
    Isometry3::from_parts(
        RobotDimensions::RIGHT_THIGH_TO_RIGHT_TIBIA,
        Orientation3::new(Vector3::y_axis() * angles.knee),
    )
}

pub fn right_ankle_to_right_tibia(angles: &LegJoints<f32>) -> Isometry3<RightAnkle, RightTibia> {
    Isometry3::from_parts(
        RobotDimensions::RIGHT_TIBIA_TO_RIGHT_ANKLE,
        Orientation3::new(Vector3::y_axis() * angles.ankle_up),
    )
}

pub fn right_foot_to_right_ankle(angles: &LegJoints<f32>) -> Isometry3<RightFoot, RightAnkle> {
    Isometry3::from_axis_angle(Vector3::x_axis() * angles.ankle_down)
}

fn right_leg_kinematics(angles: &LegJoints<f32>) -> RobotRightLegKinematics {
    let pelvis_to_robot = right_pelvis_to_robot(angles);
    let hip_to_robot = pelvis_to_robot * right_hip_to_right_pelvis(angles);
    let thigh_to_robot = hip_to_robot * right_thigh_to_right_hip(angles);
    let tibia_to_robot = thigh_to_robot * right_tibia_to_right_thigh(angles);
    let ankle_to_robot = tibia_to_robot * right_ankle_to_right_tibia(angles);
    let foot_to_robot = ankle_to_robot * right_foot_to_right_ankle(angles);
    RobotRightLegKinematics {
        pelvis_to_robot,
        hip_to_robot,
        thigh_to_robot,
        tibia_to_robot,
        ankle_to_robot,
        foot_to_robot,
        sole_to_robot: foot_to_robot * Isometry3::from(RobotDimensions::RIGHT_FOOT_TO_RIGHT_SOLE),
    }
}

pub fn right_sole_to_robot(angles: &LegJoints<f32>) -> Isometry3<RightSole, Robot> {
    right_leg_kinematics(angles).sole_to_robot
}
