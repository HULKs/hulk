use coordinate_systems::{Camera, Ground, Head, Local, Robot};
use field_mark_association::{
    AssociationInput, AssociationResult, FieldMarkAssociationParameters, GlobalAssociationInput,
    GlobalLocalizerParameters, associate_global_visual_features, associate_visual_features,
    find_detected_visual_features,
};
use linear_algebra::{IntoTransform, Isometry3, Rotation3};
use projection::{CameraMatrix, Pinhole};
use ros_z::time::Time;
use serde::Deserialize;
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationState, LocalizationStatus},
    object_detection::{Object, RobocupObjectLabel},
};

#[path = "support/geometry_oracle.rs"]
mod geometry_oracle;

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
    camera_matrix: RecordedCamera,
    detections: Vec<Object<RobocupObjectLabel>>,
    expected: Vec<ExpectedAssociation>,
}

#[derive(Debug, Deserialize)]
struct RecordedCamera {
    ground_to_robot: Isometry3<Ground, Robot>,
    robot_to_head: Isometry3<Robot, Head>,
    head_to_camera: Isometry3<Head, Camera>,
    intrinsics: Pinhole,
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
        let associate = |config: &GlobalLocalizerParameters| {
            associate_global_visual_features(GlobalAssociationInput {
                visual_features: &features,
                robot_to_ground: {
                    let (roll, pitch, _) = robot_to_local(&fixture.camera_matrix)
                        .inner
                        .rotation
                        .euler_angles();
                    Rotation3::from_euler_angles(roll, pitch, 0.0)
                },
                robot_to_camera_pixel: &CameraMatrix::new(
                    robot_to_camera(&fixture.camera_matrix),
                    fixture.camera_matrix.intrinsics,
                ),
                field_dimensions: &FieldDimensions::SPL_2025,
                parameters: config,
                heading: None,
            })
        };
        let config = global_config();
        let result = associate(&config).unwrap();
        assert_associations(&fixture, &result, &[1.0, -1.0]);
        let excessive_uncertainty = GlobalLocalizerParameters {
            detection_pixel_sigma: 10.0,
            imu_tilt_sigma: 0.1,
            mahalanobis_gate: 100.0,
            ..config
        };
        assert!(
            associate(&excessive_uncertainty).is_none(),
            "{}",
            fixture.name
        );
    }
}

#[test]
fn real_recording_tracking_fixtures_match_all_expected_landmarks() {
    for fixture in fixtures() {
        let features = find_detected_visual_features(&fixture.detections);
        let (estimate, metrics) = geometry_oracle::expected_geometry(&fixture);
        let covariance = estimate.covariance;
        assert!((covariance - covariance.transpose()).norm() < 1.0e-7);
        assert!(covariance.symmetric_eigen().eigenvalues.min() > -1.0e-7);
        let rotation = estimate.pose.inner.rotation.to_rotation_matrix();
        let field_rotation_covariance =
            rotation.matrix() * covariance.fixed_view::<3, 3>(0, 0) * rotation.matrix().transpose();
        let field_translation_covariance =
            rotation.matrix() * covariance.fixed_view::<3, 3>(3, 3) * rotation.matrix().transpose();
        // The independent fit can adjust x, y and yaw only. Height and tilt stay fixed.
        assert!(field_rotation_covariance[(0, 0)].abs() < 1.0e-8);
        assert!(field_rotation_covariance[(1, 1)].abs() < 1.0e-8);
        assert!(field_translation_covariance[(2, 2)].abs() < 1.0e-8);
        assert!((metrics.camera_height - 0.6314).abs() < 0.001);
        assert!((metrics.free_height_scale - 1.0242).abs() < 0.001);
        assert!(metrics.metric_rms < 0.16);
        assert!(metrics.pixel_rms < 6.0);
        let localization = associate_visual_features(
            AssociationInput {
                status: &LocalizationStatus {
                    time: Time::zero(),
                    epoch: 0,
                    generation: 0,
                    state: LocalizationState::Tracking,
                    heading: None,
                },
                attitude: None,
                visual_features: &features,
                robot_to_camera_pixel: &CameraMatrix::new(
                    robot_to_camera(&fixture.camera_matrix),
                    fixture.camera_matrix.intrinsics,
                ),
                tracking: Some(&estimate),
                field_dimensions: &FieldDimensions::SPL_2025,
                time: Time::from_nanos(0),
            },
            &parameters(),
        )
        .unwrap();
        assert_associations(&fixture, &localization, &[1.0]);
    }
}

fn assert_associations(fixture: &AssociationFixture, result: &AssociationResult, signs: &[f32]) {
    let mut actual: Vec<_> = result
        .associations
        .iter()
        .map(|a| {
            association_key(
                [a.detection.x(), a.detection.y()],
                [a.field_point.x(), a.field_point.y()],
            )
        })
        .collect();
    actual.sort_unstable();
    assert!(
        signs.iter().any(|&sign| {
            let mut expected: Vec<_> = fixture
                .expected
                .iter()
                .map(|a| association_key(a.detection, a.landmark.map(|v| sign * v)))
                .collect();
            expected.sort_unstable();
            actual == expected
        }),
        "{}: {actual:?}",
        fixture.name
    );
}

fn association_key(detection: [f32; 2], landmark: [f32; 2]) -> [i32; 4] {
    [detection[0], detection[1], landmark[0], landmark[1]]
        .map(|value| (value * 1000.0).round() as i32)
}

fn robot_to_camera(camera: &RecordedCamera) -> Isometry3<Robot, Camera> {
    camera.head_to_camera * camera.robot_to_head
}

// Use Ground as Local for this recording because the two frames share a horizontal plane.
fn robot_to_local(camera: &RecordedCamera) -> Isometry3<Robot, Local> {
    camera.ground_to_robot.inverse().inner.framed_transform()
}
