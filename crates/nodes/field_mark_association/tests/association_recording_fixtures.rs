use coordinate_systems::{Camera, Local, Robot};
use field_mark_association::{
    FieldMarkAssociationParameters, GlobalAssociationInput, GlobalLocalizerParameters,
    TrackingAssociationParameters, associate_global_visual_features, find_detected_visual_features,
};
use linear_algebra::{IntoTransform, Isometry3, Rotation3};
use projection::camera_matrix::CameraMatrix;
use serde::Deserialize;
use types::{
    field_dimensions::FieldDimensions,
    object_detection::{Object, RobocupObjectLabel},
};

#[path = "support/parameters.rs"]
mod test_support;
use test_support::{global_config, parameters};

fn fixtures() -> Vec<AssociationFixture> {
    let fixtures: Vec<_> = serde_json::from_str(include_str!("association_fixtures.json")).unwrap();
    assert!(!fixtures.is_empty());
    fixtures
}

#[derive(Debug, Deserialize)]
struct AssociationFixture {
    name: String,
    camera_matrix: CameraMatrix,
    detections: Vec<Object<RobocupObjectLabel>>,
    expected: Vec<ExpectedAssociation>,
}

#[derive(Debug, Deserialize)]
struct ExpectedAssociation {
    detection: [f32; 2],
    landmark: [f32; 2],
}

#[test]
fn real_recording_global_association_rejects_excessive_uncertainty() {
    for fixture in fixtures() {
        let features = find_detected_visual_features(&fixture.detections);
        assert_eq!(features.supported_feature_count(), fixture.expected.len());
        for config in [
            parameters().global_localizer,
            GlobalLocalizerParameters {
                detection_pixel_sigma: 10.0,
                imu_tilt_sigma: 0.1,
                mahalanobis_gate: 100.0,
                ..global_config()
            },
        ] {
            let result = associate_global_visual_features(GlobalAssociationInput {
                visual_features: &features,
                robot_to_ground: {
                    let (roll, pitch, _) = robot_to_local(&fixture.camera_matrix)
                        .inner
                        .rotation
                        .euler_angles();
                    Rotation3::from_euler_angles(roll, pitch, 0.0)
                },
                robot_to_camera: robot_to_camera(&fixture.camera_matrix),
                camera_intrinsic: fixture.camera_matrix.intrinsics,
                field_dimensions: &FieldDimensions::SPL_2025,
                parameters: &config,
                heading: None,
            });
            if config.detection_pixel_sigma == 2.0 {
                let result = result.unwrap();
                assert_eq!(result.associations.len(), fixture.expected.len());
                assert!(
                    [1.0, -1.0]
                        .into_iter()
                        .any(|sign| result.associations.iter().all(|a| {
                            fixture.expected.iter().any(|expected| {
                                (a.detection.x() - expected.detection[0]).abs() < 1e-3
                                    && (a.detection.y() - expected.detection[1]).abs() < 1e-3
                                    && (sign * a.field_point.x() - expected.landmark[0]).abs()
                                        < 1e-3
                                    && (sign * a.field_point.y() - expected.landmark[1]).abs()
                                        < 1e-3
                            })
                        })),
                    "{}: {:?}",
                    fixture.name,
                    result.associations
                );
            } else {
                assert!(result.is_none());
            }
        }
    }
}

fn robot_to_camera(camera: &CameraMatrix) -> Isometry3<Robot, Camera> {
    camera.head_to_camera * camera.robot_to_head
}

fn robot_to_local(camera: &CameraMatrix) -> Isometry3<Robot, Local> {
    camera.ground_to_robot.inverse().inner.framed_transform()
}
