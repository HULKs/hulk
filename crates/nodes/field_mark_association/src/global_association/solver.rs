use std::collections::HashSet;

use crate::ground_alignment::{GravityCamera, GroundPose};
use coordinate_systems::{Field, Pixel};
use linear_algebra::{Orientation2, Point2};
use nalgebra::{Matrix2, UnitQuaternion, Vector2, Vector3};
use ndarray::Array2;
use types::{
    object_detection::RobocupObjectLabel,
    visual_localization::{FieldMarkAssociation, GlobalLocalizationDebug, VisualAssociationSource},
};

use super::GlobalAssociationConfig;
use crate::{
    AssociationResult, GlobalAssociationInput, HeadingConstraint, api::PreparedAssociation,
    assignment::unique_assignment, features::FilteredDetection, map::LandmarkMap,
};

#[derive(Clone, Debug)]
pub(crate) struct Detection {
    pub id: usize,
    pub class: RobocupObjectLabel,
    pub pixel: Point2<Pixel>,
    pub confidence: f32,
    pub xy: Vector2<f32>,
}

/// Use the tilt at exposure. The fit needs no prior position or standing height.
fn camera_to_level(input: GlobalAssociationInput<'_>) -> Option<UnitQuaternion<f32>> {
    if !input.camera_intrinsic.is_valid()
        || !input
            .robot_to_camera
            .inner
            .to_homogeneous()
            .iter()
            .all(|x| x.is_finite())
        || !input
            .robot_to_ground
            .inner
            .coords
            .iter()
            .all(|x| x.is_finite())
    {
        return None;
    }
    Some((input.robot_to_ground * input.robot_to_camera.rotation().inverse()).inner)
}

fn project_detections(
    input: GlobalAssociationInput<'_>,
    rotation: UnitQuaternion<f32>,
    prepared: &PreparedAssociation,
) -> Vec<Detection> {
    let config = input.parameters;
    let pixel_rays = [
        (rotation * Vector3::x()) / input.camera_intrinsic.focals.x,
        (rotation * Vector3::y()) / input.camera_intrinsic.focals.y,
    ];
    let pixel_z_sigma = config.detection_pixel_sigma * pixel_rays[0].z.hypot(pixel_rays[1].z);
    let gate_sigma = config.mahalanobis_gate.sqrt();
    let project_detection = |&(id, class, feature): &FilteredDetection| {
        let ray = rotation * input.camera_intrinsic.bearing(feature.pixel).inner;
        let ray_z_sigma = pixel_z_sigma + config.imu_tilt_sigma * ray.xy().norm();
        if !ray.iter().all(|x| x.is_finite())
            || -ray.z
                <= (gate_sigma * ray_z_sigma).max(config.min_downward_ray_fraction * ray.norm())
        {
            return None;
        }
        let detection = Detection {
            id,
            class,
            pixel: feature.pixel,
            confidence: feature.confidence,
            xy: -ray.xy() / ray.z,
        };
        detection
            .xy
            .iter()
            .all(|x| x.is_finite())
            .then_some(detection)
    };
    prepared
        .detections
        .iter()
        .filter_map(project_detection)
        .collect()
}
