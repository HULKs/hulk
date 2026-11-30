use coordinate_systems::{Camera, Ground, Robot};
use linear_algebra::{Isometry3, Rotation3};
use projection::intrinsic::Intrinsic;
pub use types::localization::HeadingConstraint;
use types::{
    field_dimensions::FieldDimensions,
    visual_localization::{FieldMarkAssociation, GlobalLocalizationDebug, VisualAssociationSource},
};

use crate::{
    DetectedVisualFeatures, GlobalLocalizerParameters,
    features::{FilteredDetection, filter_detections},
    global_association::solver,
    map::LandmarkMap,
};

pub(crate) struct PreparedAssociation {
    pub map: LandmarkMap,
    pub detections: Vec<FilteredDetection>,
}

impl PreparedAssociation {
    pub fn new(
        features: &DetectedVisualFeatures,
        field: &FieldDimensions,
        config: GlobalLocalizerParameters,
    ) -> Option<Self> {
        let map = LandmarkMap::new(field);
        if map
            .landmarks
            .iter()
            .any(|landmark| !landmark.xy.coords().inner.iter().all(|x| x.is_finite()))
        {
            return None;
        }
        let mut detections = Vec::new();
        filter_detections(features, &map, config, &mut detections)?;
        Some(Self { map, detections })
    }
}

#[derive(Clone, Copy)]
pub struct GlobalAssociationInput<'a> {
    pub visual_features: &'a DetectedVisualFeatures,
    /// Rotation that levels the robot at exposure time without applying its heading.
    pub robot_to_ground: Rotation3<Robot, Ground>,
    pub robot_to_camera: Isometry3<Robot, Camera>,
    pub camera_intrinsic: Intrinsic,
    pub field_dimensions: &'a FieldDimensions,
    pub parameters: &'a GlobalLocalizerParameters,
    pub heading: Option<HeadingConstraint>,
}

/// Detection-to-landmark matches. Localization estimates the pose from these pairs.
pub struct AssociationResult {
    pub associations: Vec<FieldMarkAssociation>,
    pub source: VisualAssociationSource,
    pub debug: Option<GlobalLocalizationDebug>,
}

/// Generate poses from pairs of marks and refine them in image space. Without a trusted heading,
/// crossing types must match exactly and the two field halves are indistinguishable. Return one
/// of the two equivalent poses. Reject close scores, ambiguous matches at the chosen pose or an
/// incomplete search due to the work limit. Sampling can still miss a competing pose.
pub fn associate_global_visual_features(
    input: GlobalAssociationInput<'_>,
) -> Option<AssociationResult> {
    input.parameters.validate().ok()?;
    let prepared = PreparedAssociation::new(
        input.visual_features,
        input.field_dimensions,
        *input.parameters,
    )?;
    solver::associate(input, &prepared)
}
