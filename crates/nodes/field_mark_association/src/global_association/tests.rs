#![allow(dead_code, unused_imports)]
use coordinate_systems::{Camera, Field, Robot};
use linear_algebra::{Isometry3, Orientation2, Orientation3, Point2, Rotation2, Rotation3, point};
use nalgebra::{
    Matrix6, Quaternion, SMatrix, Translation3, UnitComplex, UnitQuaternion, Vector6, vector,
};
use projection::intrinsic::Intrinsic;
use ros_z::time::Time;
use serde::Deserialize;
use std::iter::repeat_n;
use std::sync::LazyLock;
use types::{
    field_dimensions::{FieldDimensions, Half, Side},
    localization::{LocalizationState, LocalizationStatus, PoseEstimate},
    object_detection::RobocupObjectLabel,
    visual_localization::VisualAssociationSource,
};

use super::{GlobalAssociationConfig, solver};
use crate::test_support::parameters;
use crate::{
    AssociationInput, AssociationResult, DetectedVisualFeature, DetectedVisualFeatures,
    FieldMarkAssociationParameters, GlobalAssociationInput, HeadingConstraint,
    associate_global_visual_features, associate_visual_features, map::LandmarkMap,
};

fn geometry() -> PoseEstimate<Robot, Field> {
    tracking_estimate(0.0)
}

fn intrinsic() -> Intrinsic {
    Intrinsic::new(vector![500.0, 500.0], point![320.0, 240.0])
}

fn robot_to_camera() -> Isometry3<Robot, Camera> {
    Isometry3::wrap(
        nalgebra::Isometry3::from_parts(
            Translation3::new(0.0, 0.0, 0.1),
            UnitQuaternion::from_euler_angles(std::f32::consts::PI, 0.0, 0.0),
        )
        .inverse(),
    )
}

fn input<'a>(
    features: &'a DetectedVisualFeatures,
    geometry: &'a PoseEstimate<Robot, Field>,
) -> AssociationInput<'a> {
    static STATUS: LazyLock<LocalizationStatus> = LazyLock::new(|| LocalizationStatus {
        time: Time::zero(),
        epoch: 0,
        generation: 0,
        state: LocalizationState::Tracking,
        heading: None,
    });
    AssociationInput {
        status: &STATUS,
        attitude: None,
        visual_features: features,
        robot_to_camera: robot_to_camera(),
        tracking: Some(geometry),
        camera_intrinsic: intrinsic(),
        field_dimensions: &FieldDimensions::SPL_2025,
        time: Time::from_nanos(1_000_000_000),
    }
}

fn global_input<'a>(
    input: AssociationInput<'a>,
    parameters: &'a GlobalAssociationConfig,
) -> GlobalAssociationInput<'a> {
    let (roll, pitch, _) = input
        .tracking
        .map_or((f64::NAN, f64::NAN, f64::NAN), |geometry| {
            geometry.pose.inner.rotation.euler_angles()
        });
    GlobalAssociationInput {
        visual_features: input.visual_features,
        robot_to_ground: Rotation3::from_euler_angles(roll as f32, pitch as f32, 0.0),
        robot_to_camera: input.robot_to_camera,
        camera_intrinsic: input.camera_intrinsic,
        field_dimensions: input.field_dimensions,
        parameters,
        heading: None,
    }
}

fn calibrated_parameters() -> FieldMarkAssociationParameters {
    let mut parameters = parameters();
    parameters.global_localizer.imu_tilt_sigma = 0.001;
    parameters.global_localizer.height_sigma = 0.001;
    parameters
}

fn project(
    landmarks: impl IntoIterator<Item = (RobocupObjectLabel, Point2<Field>)>,
    geometry: &PoseEstimate<Robot, Field>,
) -> DetectedVisualFeatures {
    let field_to_camera =
        robot_to_camera() * Isometry3::<Robot, Field>::wrap(geometry.pose.inner.cast()).inverse();
    let mut features = DetectedVisualFeatures::default();
    for (class, landmark) in landmarks {
        let pixel = intrinsic().project((field_to_camera * landmark.extend(0.0)).coords());
        let feature = DetectedVisualFeature {
            pixel,
            confidence: 0.95,
        };
        match class {
            RobocupObjectLabel::GoalPost => &mut features.goalposts,
            RobocupObjectLabel::LSpot => &mut features.l_spots,
            RobocupObjectLabel::TSpot => &mut features.t_spots,
            RobocupObjectLabel::XSpot => &mut features.x_spots,
            RobocupObjectLabel::PenaltySpot => &mut features.penalty_spots,
            RobocupObjectLabel::Ball | RobocupObjectLabel::Robot => continue,
        }
        .push(feature);
    }
    features
}

fn stationary_three() -> [(RobocupObjectLabel, Point2<Field>); 3] {
    let field = FieldDimensions::SPL_2025;
    [
        (
            RobocupObjectLabel::GoalPost,
            field.goal_post(Half::Opponent, Side::Left),
        ),
        (
            RobocupObjectLabel::GoalPost,
            field.goal_post(Half::Opponent, Side::Right),
        ),
        (
            RobocupObjectLabel::PenaltySpot,
            field.penalty_spot(Half::Opponent),
        ),
    ]
}

fn key(result: &AssociationResult) -> Vec<([f32; 2], [f32; 2])> {
    result
        .associations
        .iter()
        .map(|a| {
            (
                [a.detection.x(), a.detection.y()],
                [a.field_point.x(), a.field_point.y()],
            )
        })
        .collect()
}

fn tracking_estimate(covariance: f64) -> PoseEstimate<Robot, Field> {
    PoseEstimate {
        pose: Isometry3::wrap(nalgebra::Isometry3::translation(2.0, 0.0, 0.45)),
        covariance: SMatrix::identity() * covariance,
    }
}

#[derive(Deserialize)]
pub(super) struct RecordedStartup {
    time_ns: u64,
    imu_before: (u64, [f32; 3]),
    imu_after: (u64, [f32; 3]),
    robot_to_camera: Isometry3<Robot, Camera>,
    camera_intrinsic: Intrinsic,
    field_dimensions: FieldDimensions,
    goalposts: Vec<[f32; 3]>,
    l_spots: Vec<[f32; 3]>,
    t_spots: Vec<[f32; 3]>,
    #[serde(default)]
    penalty_spots: Vec<[f32; 3]>,
}

impl RecordedStartup {
    pub(super) fn epoch4() -> Self {
        serde_json::from_str(include_str!("robot45_epoch4_startup.json")).unwrap()
    }

    pub(super) fn load() -> Self {
        serde_json::from_str(include_str!("robot45_startup.json")).unwrap()
    }

    pub(super) fn features(&self) -> DetectedVisualFeatures {
        let features = |values: &[[f32; 3]]| {
            values
                .iter()
                .map(|&[x, y, confidence]| DetectedVisualFeature {
                    pixel: point![x, y],
                    confidence,
                })
                .collect()
        };
        DetectedVisualFeatures {
            goalposts: features(&self.goalposts),
            l_spots: features(&self.l_spots),
            t_spots: features(&self.t_spots),
            penalty_spots: features(&self.penalty_spots),
            ..Default::default()
        }
    }

    pub(super) fn input<'a>(
        &'a self,
        features: &'a DetectedVisualFeatures,
        parameters: &'a GlobalAssociationConfig,
    ) -> GlobalAssociationInput<'a> {
        let rotation = |(_, [r, p, y]): (u64, [f32; 3])| UnitQuaternion::from_euler_angles(r, p, y);
        let fraction = (self.time_ns - self.imu_before.0) as f32
            / (self.imu_after.0 - self.imu_before.0) as f32;
        let (roll, pitch, _) = rotation(self.imu_before)
            .slerp(&rotation(self.imu_after), fraction)
            .euler_angles();
        GlobalAssociationInput {
            visual_features: features,
            robot_to_ground: Rotation3::from_euler_angles(roll, pitch, 0.0),
            robot_to_camera: self.robot_to_camera,
            camera_intrinsic: self.camera_intrinsic,
            field_dimensions: &self.field_dimensions,
            parameters,
            heading: None,
        }
    }
}

fn sparse_retained_covariance() -> Matrix6<f64> {
    // Diagonal covariance from the sparse simulator just before it lost tracking at 7.9 s.
    SMatrix::from_diagonal(&Vector6::new(
        0.00066995865,
        0.000579513,
        0.002903463,
        1.0588479,
        0.9564871,
        0.9908409,
    ))
}
