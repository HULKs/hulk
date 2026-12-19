use nalgebra::{Matrix6, Vector6};
use std::iter::repeat_n;

use super::*;

#[test]
fn tracking_keeps_opponent_half_prediction() {
    let mut geometry = tracking_estimate(0.0001);
    let features = project(stationary_three(), &geometry);
    let mut map = crate::AssociationMap::default();
    let parameters = parameters();
    let frame = input(&features, &geometry);
    let result = map.associate(frame, &parameters).unwrap();
    assert_eq!(result.associations.len(), 3);
    assert!(result.associations.iter().all(|a| a.field_point.x() > 0.0));

    let goalposts = project(stationary_three().into_iter().take(2), &geometry);
    let refreshed = map
        .associate(input(&goalposts, &geometry), &parameters)
        .unwrap();
    assert_eq!(refreshed.associations.len(), 2);

    let longer = FieldDimensions {
        length: 12.0,
        ..FieldDimensions::SPL_2025
    };
    assert!(
        map.associate(
            AssociationInput {
                field_dimensions: &longer,
                ..frame
            },
            &parameters
        )
        .is_none()
    );
    assert!(map.associate(frame, &parameters).is_some());
    geometry.pose.inner.translation.x = f64::NAN;
    assert!(
        map.associate(input(&features, &geometry), &parameters)
            .is_none()
    );
}

#[test]
fn tracking_covariance_widens_the_gate_but_not_the_distance_limit() {
    for robot_x in [1.0, 2.0] {
        let mut geometry = geometry();
        geometry.pose.inner.translation.x = robot_x;
        let features = project(stationary_three(), &geometry);
        let mut parameters = calibrated_parameters();
        // Generate the observations at the true pose, then shift the prior by 20 pixels.
        geometry.pose.inner.translation.x += 20.0 * 0.55 / 500.0;
        assert!(associate_visual_features(input(&features, &geometry), &parameters).is_none());
        geometry.covariance = SMatrix::identity() * 0.001;
        assert_eq!(
            associate_visual_features(input(&features, &geometry), &parameters)
                .unwrap()
                .associations
                .len(),
            3,
            "robot x {robot_x}"
        );
        parameters.tracking.max_pixel_distance = 19.0;
        assert!(associate_visual_features(input(&features, &geometry), &parameters).is_none());
    }
}

#[test]
fn tracking_rejects_invalid_covariance_and_ambiguous_assignment() {
    let mut geometry = geometry();
    let features = project(stationary_three(), &geometry);
    let parameters = parameters();
    let mut invalid_covariances = vec![SMatrix::identity() * f64::NAN, -SMatrix::identity()];
    let mut nonsymmetric = SMatrix::identity();
    nonsymmetric[(0, 1)] = 0.1;
    invalid_covariances.push(nonsymmetric);
    let mut indefinite = SMatrix::identity();
    indefinite[(0, 1)] = 2.0;
    indefinite[(1, 0)] = 2.0;
    invalid_covariances.push(indefinite);
    for covariance in invalid_covariances {
        geometry.covariance = covariance;
        assert!(associate_visual_features(input(&features, &geometry), &parameters).is_none());
    }
    geometry = tracking_estimate(1.0);
    let field = FieldDimensions::SPL_2025;
    let features = project(
        [
            stationary_three()[0],
            stationary_three()[1],
            (
                RobocupObjectLabel::XSpot,
                point![0.0, field.center_circle_diameter / 4.0],
            ),
        ],
        &geometry,
    );
    assert!(associate_visual_features(input(&features, &geometry), &parameters).is_none());
}

#[test]
fn tracking_joint_assignment_keeps_plausible_rivals_outside_the_distance_limit() {
    let mut geometry = geometry();
    geometry.pose.inner.translation.vector.y = 0.375;
    let features = project(
        [
            stationary_three()[0],
            stationary_three()[1],
            stationary_three()[2],
            (RobocupObjectLabel::XSpot, point![0.0, 0.365]),
        ],
        &geometry,
    );
    let mut parameters = parameters();
    parameters.tracking.max_pixel_distance = 340.0;
    // At robot y = 0.375 the centre and +y crossing have mirror-image pixel covariances.
    // The centre is 332 px away and the alternative is 350 px away. Applying the output limit
    // before scoring would hide the alternative and make the centre look unique.
    geometry = tracking_estimate(1.0);
    geometry.pose.inner.translation.vector.y = 0.375;
    assert!(associate_visual_features(input(&features, &geometry), &parameters).is_none());
}

#[test]
fn tracking_high_covariance_keeps_distinct_opponent_landmarks() {
    let mut geometry = geometry();
    let features = project(stationary_three(), &geometry);
    let expected = [
        features.goalposts[0],
        features.goalposts[1],
        features.penalty_spots[0],
    ]
    .into_iter()
    .zip(stationary_three())
    .map(|(feature, (_, point))| (feature.pixel, point))
    .collect::<Vec<_>>();
    let parameters = parameters();
    geometry.covariance = sparse_retained_covariance();
    let result = associate_visual_features(input(&features, &geometry), &parameters).unwrap();
    assert_eq!(result.associations.len(), 3);
    for association in &result.associations {
        assert!(expected.contains(&(association.detection, association.field_point.xy())));
        assert!(association.field_point.x() > 0.0);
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

#[test]
fn tracking_uses_raw_image_features_even_when_their_rays_reach_the_horizon() {
    let mut geometry = geometry();
    geometry.pose = Isometry3::from_translation(linear_algebra::vector![0.0, 0.0, 0.45]);
    let robot_to_camera = Isometry3::<Robot, Camera>::wrap(nalgebra::Isometry3::rotation(vector![
        0.0,
        -std::f32::consts::FRAC_PI_2,
        0.0
    ]));
    let observe = |field: Point2<Field>| {
        let pixel = intrinsic()
            .project(
                (robot_to_camera
                    * Isometry3::<Robot, Field>::wrap(geometry.pose.inner.cast()).inverse()
                    * field.extend(0.0))
                .coords(),
            )
            .unwrap();
        // A shared camera height error can explain the elevation residuals. The observed rays are
        // horizontal, though, so they never hit the ground.
        DetectedVisualFeature {
            pixel: point![320.0, pixel.y()],
            confidence: 0.95,
        }
    };
    let mut features = DetectedVisualFeatures {
        goalposts: vec![
            observe(stationary_three()[0].1),
            observe(stationary_three()[1].1),
        ],
        penalty_spots: vec![observe(stationary_three()[2].1)],
        ..Default::default()
    };
    features.goalposts.push(DetectedVisualFeature {
        pixel: point![f32::NAN, 0.0],
        confidence: 1.0,
    });
    features.penalty_spots.push(DetectedVisualFeature {
        pixel: point![10.0, 10.0],
        confidence: f32::NAN,
    });
    geometry.covariance[(5, 5)] = 0.25_f64.powi(2);
    let mut input = input(&features, &geometry);
    let camera = CameraMatrix::new(robot_to_camera, intrinsic());
    input.robot_to_camera_pixel = &camera;
    assert!(
        solver::preprocess(global_input(input, &global_config()))
            .unwrap()
            .1
            .is_empty()
    );
    let result = associate_visual_features(input, &parameters()).unwrap();
    assert_eq!(result.associations.len(), 3);
    assert!(result.associations.iter().all(|a| a.field_point.x() > 0.0));
    assert!(
        result.debug.is_none(),
        "pixel residuals must not be labeled as metric RMS"
    );
}

#[test]
fn tracking_filters_duplicates_but_rejects_input_and_retained_overflow() {
    let geometry = tracking_estimate(0.0001);
    let parameters = parameters();
    let mut features = project(stationary_three(), &geometry);
    let duplicate = features.goalposts[0];
    features.goalposts.push(duplicate);
    assert_eq!(
        associate_visual_features(input(&features, &geometry), &parameters)
            .unwrap()
            .associations
            .len(),
        3
    );
    features.goalposts.extend(repeat_n(duplicate, 125));
    assert_eq!(features.supported_feature_count(), 129);
    assert!(associate_visual_features(input(&features, &geometry), &parameters).is_none());
    let mut features = project(stationary_three(), &geometry);
    features
        .goalposts
        .extend((0..30).map(|i| DetectedVisualFeature {
            pixel: point![40000.0 + i as f32 * 10.0, 40000.0],
            confidence: 0.95,
        }));
    assert_eq!(features.supported_feature_count(), 33);
    assert!(associate_visual_features(input(&features, &geometry), &parameters).is_none());
}
