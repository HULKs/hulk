use coordinate_systems::{Field, Ground, ImuReference, LeftCameraPixel, Robot};
use linear_algebra::{Orientation2, Orientation3, Rotation3};
use projection::CameraMatrix;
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
    pub robot_to_camera_pixel: &'a CameraMatrix<Robot, LeftCameraPixel>,
    pub field_dimensions: &'a FieldDimensions,
    pub time: Time,
}

#[derive(Clone, Copy)]
pub struct GlobalAssociationInput<'a> {
    pub visual_features: &'a DetectedVisualFeatures,
    /// Rotation that levels the robot at exposure time without applying its heading.
    pub robot_to_ground: Rotation3<Robot, Ground>,
    pub robot_to_camera_pixel: &'a CameraMatrix<Robot, LeftCameraPixel>,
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
    /// Tracking misses allow global recovery; exhausting joint search rejects the frame.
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
        if input.status.state == LocalizationState::Tracking {
            match tracking::associate(input, parameters, prepared) {
                Ok(local) => return Some(local),
                Err(tracking::TrackingFailure::Exhausted) => return None,
                Err(tracking::TrackingFailure::Miss) => {}
            }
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
                robot_to_camera_pixel: input.robot_to_camera_pixel,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DetectedVisualFeature, test_support::parameters};
    use coordinate_systems::Camera;
    use linear_algebra::{Isometry3, point};
    use nalgebra::{Matrix6, vector};
    use projection::Pinhole;
    use types::object_detection::RobocupObjectLabel;

    #[test]
    fn only_a_tracking_miss_allows_global_recovery() {
        let field = FieldDimensions::SPL_2025;
        let map = LandmarkMap::new(&field);
        let intrinsic = Pinhole::new(vector![500.0, 500.0], point![320.0, 240.0]);
        let robot_to_camera =
            Isometry3::<Robot, Camera>::wrap(nalgebra::Isometry3::rotation(vector![
                std::f32::consts::PI,
                0.0,
                0.0
            ]));
        let features = DetectedVisualFeatures {
            l_spots: map.landmarks_for_class(RobocupObjectLabel::LSpot)[..5]
                .iter()
                .map(|&id| {
                    let point = map.landmarks[id].xy;
                    let camera = robot_to_camera * point![point.x(), point.y(), -1.0];
                    DetectedVisualFeature {
                        pixel: intrinsic.project(camera.coords()).unwrap(),
                        confidence: 0.95,
                    }
                })
                .collect(),
            ..Default::default()
        };
        let status = LocalizationStatus {
            time: Time::zero(),
            epoch: 0,
            generation: 0,
            state: LocalizationState::Tracking,
            heading: None,
        };
        let miss = PoseEstimate {
            pose: Isometry3::wrap(nalgebra::Isometry3::translation(100.0, 0.0, 1.0)),
            covariance: Matrix6::zeros(),
        };
        let input = AssociationInput {
            status: &status,
            attitude: Some(Orientation3::from_euler_angles(0.0, 0.0, 0.0)),
            tracking: Some(&miss),
            visual_features: &features,
            robot_to_camera_pixel: &CameraMatrix::new(robot_to_camera, intrinsic),
            field_dimensions: &field,
            time: Time::from_nanos(1),
        };
        let mut parameters = parameters();
        parameters.global_localizer.imu_tilt_sigma = 0.001;
        parameters.global_localizer.height_sigma = 0.001;
        parameters.global_localizer.min_camera_height = 0.99;
        parameters.global_localizer.max_camera_height = 1.01;
        parameters.global_localizer.max_work = 15_000;
        let mut dispatcher = AssociationMap::default();
        let recovered = dispatcher.associate(input, &parameters).unwrap();
        assert_eq!(recovered.source, VisualAssociationSource::Global);

        // All 12 L landmarks gate for each row, requiring 160,140 extensions.
        let estimate = PoseEstimate {
            pose: Isometry3::wrap(nalgebra::Isometry3::translation(0.0, 0.0, 1.0)),
            covariance: Matrix6::identity() * 100.0,
        };
        let dense = AssociationInput {
            tracking: Some(&estimate),
            ..input
        };
        assert!(dispatcher.associate(dense, &parameters).is_none());
    }
}
