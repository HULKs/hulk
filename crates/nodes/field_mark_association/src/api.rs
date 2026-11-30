use coordinate_systems::{Camera, Field, Ground, ImuReference, Robot};
use linear_algebra::{Isometry3, Orientation2, Orientation3, Rotation3};
use projection::intrinsic::Intrinsic;
use ros_z::time::Time;
pub use types::localization::HeadingConstraint;
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationState, LocalizationStatus, PoseEstimate},
    visual_localization::{FieldMarkAssociation, GlobalLocalizationDebug, VisualAssociationSource},
};

use crate::{
    DetectedVisualFeatures, FieldMarkAssociationParameters, GlobalLocalizerParameters,
    features::{FilteredDetection, filter_detections},
    global_association::solver,
    map::LandmarkMap,
    tracking,
};

/// Landmark map and detection storage reused across exposures.
#[derive(Default)]
pub struct AssociationMap {
    cached: Option<(FieldDimensions, PreparedAssociation)>,
}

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

/// Sensor readings at exposure time and a matching pose prediction, if available.
#[derive(Clone, Copy)]
pub struct AssociationInput<'a> {
    pub status: &'a LocalizationStatus,
    pub attitude: Option<Orientation3<ImuReference>>,
    pub tracking: Option<&'a PoseEstimate<Robot, Field>>,
    pub visual_features: &'a DetectedVisualFeatures,
    pub robot_to_camera: Isometry3<Robot, Camera>,
    pub camera_intrinsic: Intrinsic,
    pub field_dimensions: &'a FieldDimensions,
    pub time: Time,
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

/// Standalone association with parameter validation.
pub fn associate_visual_features(
    input: AssociationInput<'_>,
    parameters: &FieldMarkAssociationParameters,
) -> Option<AssociationResult> {
    parameters.validate().ok()?;
    AssociationMap::default().associate(input, parameters)
}

impl AssociationMap {
    /// Associate at exposure time with settings already checked by
    /// [`FieldMarkAssociationParameters::validate`].
    pub fn associate(
        &mut self,
        input: AssociationInput<'_>,
        parameters: &FieldMarkAssociationParameters,
    ) -> Option<AssociationResult> {
        if input.status.state == LocalizationState::LostTrack && input.time <= input.status.time {
            return None;
        }
        let prepared = self.prepare(
            input.visual_features,
            input.field_dimensions,
            parameters.global_localizer,
        )?;
        if input.status.state == LocalizationState::Tracking
            && let Some(local) = tracking::associate(input, parameters, prepared)
        {
            return Some(local);
        }
        let attitude = input.attitude?;
        let (roll, pitch, yaw) = attitude.euler_angles();
        let heading = if input.status.state != LocalizationState::Startup {
            match input.status.heading {
                Some(reference) => {
                    Some(reference.at(input.time, Orientation2::new(f64::from(yaw)))?)
                }
                None => None,
            }
        } else {
            None
        };
        solver::associate(
            GlobalAssociationInput {
                visual_features: input.visual_features,
                robot_to_ground: Rotation3::from_euler_angles(roll, pitch, 0.0),
                robot_to_camera: input.robot_to_camera,
                camera_intrinsic: input.camera_intrinsic,
                field_dimensions: input.field_dimensions,
                parameters: &parameters.global_localizer,
                heading,
            },
            prepared,
        )
    }

    fn prepare(
        &mut self,
        features: &DetectedVisualFeatures,
        field: &FieldDimensions,
        config: GlobalLocalizerParameters,
    ) -> Option<&PreparedAssociation> {
        if self
            .cached
            .as_ref()
            .is_none_or(|(cached, _)| cached != field)
        {
            let prepared = PreparedAssociation::new(features, field, config)?;
            return Some(&self.cached.insert((*field, prepared)).1);
        }
        let (_, prepared) = self.cached.as_mut()?;
        filter_detections(features, &prepared.map, config, &mut prepared.detections)?;
        Some(prepared)
    }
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
