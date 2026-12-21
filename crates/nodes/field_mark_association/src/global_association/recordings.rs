use coordinate_systems::{LeftCameraPixel, Robot};
use linear_algebra::{Rotation3, point};
use nalgebra::UnitQuaternion;
use projection::CameraMatrix;
use serde::Deserialize;
use types::field_dimensions::FieldDimensions;

use super::GlobalAssociationConfig;
use crate::{DetectedVisualFeature, DetectedVisualFeatures, GlobalAssociationInput};

#[derive(Deserialize)]
pub(super) struct RecordedStartup {
    time_ns: u64,
    imu_before: (u64, [f32; 3]),
    imu_after: (u64, [f32; 3]),
    robot_to_camera_pixel: CameraMatrix<Robot, LeftCameraPixel>,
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

    pub(super) fn epoch4_good() -> Self {
        serde_json::from_str(include_str!("robot45_epoch4_good.json")).unwrap()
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
            robot_to_camera_pixel: &self.robot_to_camera_pixel,
            field_dimensions: &self.field_dimensions,
            parameters,
            heading: None,
        }
    }
}
