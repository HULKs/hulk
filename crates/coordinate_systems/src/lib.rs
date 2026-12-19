use approx_derive::{AbsDiffEq, RelativeEq};
use serde::{Deserialize, Serialize};

macro_rules! generate_coordinate_system {
    ($($(#[$doc:meta])* $i:ident),* $(,)?) => {
        $(
            #[derive(
                Clone,
                Copy,
                Debug,
                Default,
                Deserialize,
                Eq,
                Hash,
                PartialEq,
                Serialize,
                RelativeEq,
                AbsDiffEq,
                ros_z::Message,
            )]
            #[abs_diff_eq(epsilon_type = f32)]
            $(#[$doc])*
            pub struct $i;
        )*
    }
}

generate_coordinate_system!(
    /// 3D coordinate system centered on the robot.
    ///
    /// Origin: hip of the robot
    /// X axis pointing forward
    /// Y axis pointing left
    Robot,
    /// 2D coordinate system centered on the robot.
    ///
    /// Origin: center between [LeftSole] and [RightSole], projected onto the ground.
    /// X axis pointing forward
    Ground,
    /// 2D odometry frame fixed at the startup pose of one odometry source.
    ///
    /// Origin: robot [Ground] frame when the odometry source starts.
    /// X axis pointing along the startup ground-frame X axis.
    /// Y axis pointing along the startup ground-frame Y axis.
    Odometry,
    /// Gravity-aligned frame for the robot's 3D trajectory. The epoch and generation identify the
    /// frame. Start at zero x, y and yaw with tilt from the IMU. The first visual fix recentres x
    /// and y, estimates height and advances the generation without changing the heading
    /// convention. Leaving Damping starts a new epoch.
    Local,
    /// The IMU uses gravity to define vertical. Its zero heading can drift slowly and is
    /// independent of both Local and Field.
    ImuReference,
    /// coordinate system used to express feet positions in the walking engine.
    ///
    /// Origin: below the robot's hip
    /// X axis pointing forward
    /// Y axis pointing left
    Walk,
    /// Represents the coordinate system of the ground frame next to the upcoming support foot.
    ///
    /// The UpcomingSupport frame helps the robot to anticipate and plan the placement of its foot
    /// for the next step.
    ///
    /// This frame is used by the walking engine to plan steps. Its origin is located at the point
    /// where the ground will be once the current step is completed and walking were to stop in the
    /// following step (zero-step). In other words, it is the coordinate frame equal to the ground
    /// frame where the current swing foot is, assuming it becoming support foot this control frame.
    /// Planning always assumes that the current step is ending this very frame to be able to plan
    /// the next, if walking determines that it actually ended this frame.
    ///
    /// Note:
    /// - "Upcoming support foot" refers to the foot that will become the new support foot after
    ///   the current swing foot lands.
    UpcomingSupport,
    /// 2D coordinate system centered on the field, independent of game-controller side.
    ///
    /// Origin: center of the field
    /// X axis pointing towards the home-side opponent goal before any side-dependent flip
    World,
    /// 2D coordinate system centered on the field,
    ///
    /// Origin: center of the field
    /// X axis pointing towards the opponent goal
    Field,
    /// 2D field coordinates normalized by half the field length and width.
    ///
    /// Origin: center of the field
    /// Own goal-line center: (-1, 0), opponent goal-line center: (1, 0)
    /// Y axis pointing left towards the touchline at y = 1
    NormalizedField,
    /// 3D coordinate system centered on the left camera.
    LeftCamera,
    /// 3D Intrinsic coordinate system of the camera.
    ///
    /// Origin: center of the camera model
    /// X axis pointing right, Y axis pointing down, Z axis pointing forward
    NormalizedDeviceCoordinates,
    /// 2D coordinate system of the left camera image.
    ///
    /// Origin: top left corner of the image
    /// X axis points right
    /// Y axis points down
    LeftCameraPixel,
    /// 2D Coordinate system of the camera image.
    /// Same as [Pixel] but the dimensions are normalized to (0.0, 1.0) of the image width and height.
    NormalizedPixel,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf
    Head,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf
    Neck,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf
    Torso,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftInnerShoulder,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftOuterShoulder,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftUpperArm,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftForearm,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightInnerShoulder,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightOuterShoulder,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightUpperArm,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightForearm,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftPelvis,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftHip,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftThigh,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftTibia,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftAnkle,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftFoot,
    /// Same as [LeftFoot] but shifted down to the sole.
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    LeftSole,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightPelvis,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightHip,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightThigh,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightTibia,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightAnkle,
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightFoot,
    /// Same as [RightFoot] but shifted down to the sole.
    /// See [official documentation](https://booster.feishu.cn/wiki/AHctwLAYjiyThnkZctIc6iYunmf)
    RightSole,
    /// 2D Coordinate System for Twix Widgets
    ///
    /// Origin: top left corner of the image
    /// X axis points right
    /// Y axis points down
    Screen,
);

pub use {LeftCamera as Camera, LeftCameraPixel as Pixel};
