use super::*;
use crate::test_support::{global_config, parameters};
use crate::{DetectedVisualFeature, DetectedVisualFeatures, features::filter_detections};
use linear_algebra::point;
use ndarray::array;
use projection::Pinhole;
use types::field_dimensions::FieldDimensions;
use types::object_detection::RobocupObjectLabel;

fn map() -> LandmarkMap {
    LandmarkMap::new(&FieldDimensions::SPL_2025)
}

#[test]
fn covariance_numerical_tolerances_are_applied() {
    let parameters = parameters().tracking;
    let mut covariance = Matrix6::identity();
    covariance[(0, 1)] = 5.0e-5;
    assert!(!valid_covariance(covariance, parameters));
    covariance[(0, 1)] = f64::from(COVARIANCE_SYMMETRY_TOLERANCE);
    assert!(valid_covariance(covariance, parameters));
    covariance[(0, 1)] *= 1.000001;
    assert!(!valid_covariance(covariance, parameters));
    covariance = Matrix6::identity();
    covariance[(0, 0)] = -5.0e-6;
    assert!(!valid_covariance(covariance, parameters));
    covariance[(0, 0)] = -f64::from(COVARIANCE_PSD_TOLERANCE);
    assert!(valid_covariance(covariance, parameters));
    covariance[(0, 0)] *= 1.000001;
    assert!(!valid_covariance(covariance, parameters));
}

#[test]
fn retained_detection_limit_can_exceed_the_old_ceiling() {
    let map = map();
    let features = DetectedVisualFeatures {
        penalty_spots: (0..33)
            .map(|index| DetectedVisualFeature {
                pixel: point![index as f32 * 10.0, 100.0],
                confidence: 1.0,
            })
            .collect(),
        ..Default::default()
    };
    let mut config = global_config();
    let mut detections = Vec::new();
    assert!(filter_detections(&features, &map, config, &mut detections).is_none());
    config.max_retained_detections = 33;
    config.validate().unwrap();
    filter_detections(&features, &map, config, &mut detections).unwrap();
    assert_eq!(detections.len(), 33);
    assert!(detections.iter().map(|detection| detection.id).eq(0..33));
}

fn detection(class: RobocupObjectLabel, pixel: Point2<Pixel>) -> FilteredDetection {
    FilteredDetection {
        id: 0,
        class,
        pixel,
        confidence: 0.95,
    }
}

fn prediction(
    pixel: Point2<Pixel>,
    jacobian: Matrix2x6<f64>,
    noise: &PredictionNoise,
) -> Prediction {
    Prediction {
        pixel,
        covariance: jacobian * noise.pose * jacobian.transpose()
            + Matrix2::identity() * noise.pixel_variance,
        jacobian,
    }
}

struct MatchingCase {
    map: LandmarkMap,
    noise: PredictionNoise,
    predictions: Vec<Option<Prediction>>,
    parameters: FieldMarkAssociationParameters,
}

impl MatchingCase {
    fn new(pose_variance: f64) -> Self {
        let map = map();
        Self {
            predictions: vec![None; map.landmarks.len()],
            map,
            noise: PredictionNoise {
                pose: Matrix6::identity() * pose_variance,
                pixel_variance: 4.0,
            },
            parameters: parameters(),
        }
    }

    fn predict(
        &mut self,
        class: RobocupObjectLabel,
        index: usize,
        pixel: Point2<Pixel>,
        jacobian: Matrix2x6<f64>,
    ) {
        let id = self.map.landmarks_for_class(class)[index];
        self.predictions[id] = Some(prediction(pixel, jacobian, &self.noise));
    }

    fn associate(&self, detections: &[FilteredDetection]) -> Option<AssociationResult> {
        match_predictions(
            detections,
            &self.map,
            &self.predictions,
            &self.noise,
            &self.parameters,
        )
        .ok()
    }

    fn gates(&self, detections: &[FilteredDetection]) -> Array2<f64> {
        prediction_log_likelihoods(
            detections,
            &self.map,
            &self.predictions,
            self.parameters.global_localizer.mahalanobis_gate,
        )
        .unwrap()
    }
}

#[test]
fn joint_gate_preserves_the_configured_two_dimensional_tail_probability() {
    for (features, expected) in [
        (1, 9.210000038146973),
        (2, 13.276312533583777),
        (3, 16.8114628871141),
        (4, 20.089770800934367),
        (5, 23.20875750966771),
    ] {
        assert!((joint_mahalanobis_gate(9.21, features) - expected).abs() < 1.0e-11);
    }
    for gate in [0.01, 1.0, 9.21, 100.0, 1000.0] {
        let target_tail = (-f64::from(gate) / 2.0).exp();
        for features in 1..=5 {
            let half = joint_mahalanobis_gate(gate, features) / 2.0;
            let tail = (-half).exp()
                * (0..features)
                    .map(|k| half.powi(k as i32) / (1..=k).map(|i| i as f64).product::<f64>())
                    .sum::<f64>();
            assert!(
                (tail / target_tail - 1.0).abs() < 1.0e-11,
                "gate={gate} features={features} tail={tail} expected={target_tail}"
            );
        }
    }
    // Here exp(-g/2) rounds to one. The lower tail still gives a positive quantile.
    for gate in [f32::from_bits(1), f32::MIN_POSITIVE] {
        let confidence = -(-f64::from(gate) / 2.0).exp_m1();
        for features in 2..=5 {
            let quantile = joint_mahalanobis_gate(gate, features);
            let leading_cdf = (quantile / 2.0).powi(features as i32)
                / (1..=features).map(|i| i as f64).product::<f64>();
            assert!(quantile > f64::from(gate));
            assert!((leading_cdf / confidence - 1.0).abs() < 1.0e-6);
        }
    }
    for features in 1..=5 {
        let quantile = joint_mahalanobis_gate(f32::MAX, features);
        assert!(quantile.is_finite() && quantile >= f64::from(f32::MAX));
    }
}

#[test]
fn joint_residual_uses_dimension_calibration_without_losing_its_absolute_gate() {
    let class = RobocupObjectLabel::LSpot;
    for n in 3..=5 {
        let detections = (0..n)
            .map(|row| detection(class, point![30.0 * row as f32, 0.0]))
            .collect::<Vec<_>>();
        let mut case = MatchingCase::new(0.0);
        let marginal_gate = case.parameters.global_localizer.mahalanobis_gate;
        let joint_gate = joint_mahalanobis_gate(marginal_gate, n);
        for (total_error, accepted) in [
            ((f64::from(marginal_gate) + joint_gate) / 2.0, true),
            (joint_gate + 1.0, false),
        ] {
            let shift = (case.noise.pixel_variance * total_error / n as f64).sqrt() as f32;
            for (row, detection) in detections.iter().enumerate() {
                case.predict(
                    class,
                    row,
                    point![detection.pixel.x() + shift, 0.0],
                    Matrix2x6::zeros(),
                );
            }
            let gates = case.gates(&detections);
            assert!(
                gates.rows().into_iter().all(|row| row
                    .iter()
                    .filter(|score| score.is_finite())
                    .count()
                    == 1)
            );
            let result = case.associate(&detections);
            assert_eq!(
                result.is_some(),
                accepted,
                "n={n} error={total_error} gate={joint_gate}"
            );
            if let Some(result) = result {
                assert_eq!(result.associations.len(), n);
            }
        }
    }
}

#[test]
fn covariance_volume_does_not_reward_a_distant_plausible_rival() {
    let mut case = MatchingCase::new(1.0);
    let mut detections = Vec::with_capacity(3);
    for (index, class) in [
        RobocupObjectLabel::LSpot,
        RobocupObjectLabel::TSpot,
        RobocupObjectLabel::PenaltySpot,
    ]
    .into_iter()
    .enumerate()
    {
        let pixel = point![100.0 + index as f32 * 100.0, 100.0];
        case.predict(
            class,
            0,
            point![pixel.x() + 1.0, pixel.y() + 1.0],
            Matrix2x6::zeros(),
        );
        detections.push(detection(class, pixel));
    }
    // The wrong match has a smaller Mahalanobis error (0.02 vs 0.5) only because its
    // covariance is huge. The Gaussian volume penalty should make it lose.
    case.predict(
        RobocupObjectLabel::LSpot,
        1,
        point![10100.0, 10100.0],
        Matrix2x6::identity() * 1.0e5,
    );
    let result = case.associate(&detections).unwrap();
    assert_eq!(result.associations.len(), 3);
    for (association, feature) in result.associations.iter().zip(detections) {
        assert_eq!(association.detection, feature.pixel);
        assert_eq!(
            association.field_point.xy(),
            case.map.landmarks[case.map.landmarks_for_class(feature.class)[0]].xy
        );
    }
}

#[test]
fn joint_triples_distinguish_inconsistent_neighbors_but_reject_shared_ambiguity() {
    let mut case = MatchingCase::new(10000.0);
    let classes = [
        RobocupObjectLabel::LSpot,
        RobocupObjectLabel::TSpot,
        RobocupObjectLabel::PenaltySpot,
    ];
    let detections = [
        detection(classes[0], point![100.0, 100.0]),
        detection(classes[1], point![200.0, 100.0]),
        detection(classes[2], point![400.0, 100.0]),
    ];
    for (row, feature) in detections.iter().enumerate() {
        case.predict(feature.class, 0, feature.pixel, Matrix2x6::identity());
        case.predict(
            feature.class,
            1,
            point![
                feature.pixel.x() + [8.0, -8.0, 16.0][row],
                feature.pixel.y()
            ],
            Matrix2x6::identity(),
        );
    }
    let result = case.associate(&detections).unwrap();
    for (association, class) in result.associations.iter().zip(classes) {
        assert_eq!(
            association.field_point.xy(),
            case.map.landmarks[case.map.landmarks_for_class(class)[0]].xy
        );
    }

    // All three alternatives share the same shift, so geometry cannot separate them.
    for feature in &detections {
        case.predict(
            feature.class,
            1,
            point![feature.pixel.x() + 8.0, feature.pixel.y()],
            Matrix2x6::identity(),
        );
    }
    assert!(case.associate(&detections).is_none());

    // For a shared 8 px shift in x, Δ log L = (3 * 8^2) / (2 * (4 + 3 * 10000)).
    let score_ratio = case.parameters.tracking.score_ratio;
    case.parameters.tracking.score_ratio = 1.002;
    assert!(case.associate(&detections).is_some());
    case.parameters.tracking.score_ratio = 1.004;
    assert!(case.associate(&detections).is_none());
    case.parameters.tracking.score_ratio = score_ratio;

    // Ignoring alternatives outside the output limit would make this match look unique.
    for feature in &detections {
        for (index, shift) in [-79.0, 81.0].into_iter().enumerate() {
            case.predict(
                feature.class,
                index,
                point![feature.pixel.x() + shift, feature.pixel.y()],
                Matrix2x6::identity(),
            );
        }
    }
    assert!(case.associate(&detections).is_none());
    for class in classes {
        case.predictions[case.map.landmarks_for_class(class)[1]] = None;
    }
    assert_eq!(case.associate(&detections).unwrap().associations.len(), 3);
    let mut zero_confidence = detections;
    zero_confidence[0].confidence = 0.0;
    assert!(case.associate(&zero_confidence).is_none());

    // Even the only possible triple must fail if its residuals contradict one another.
    let class = classes[0];
    case.predictions[case.map.landmarks_for_class(class)[0]]
        .as_mut()
        .unwrap()
        .pixel = detections[0].pixel;
    assert!(case.associate(&detections).is_none());
}

#[test]
fn marginal_assignment_prefers_an_exact_detection_over_a_more_confident_outlier() {
    let class = RobocupObjectLabel::LSpot;
    let mut case = MatchingCase::new(0.0);
    let mut detections = Vec::new();
    for row in 0..5 {
        let pixel = point![30.0 * row as f32, 0.0];
        case.predict(class, row, pixel, Matrix2x6::zeros());
        detections.push(detection(class, pixel));
    }
    detections[0].confidence = 0.8;
    // Confidence 0.95, squared Mahalanobis error 6² / 4 = 9, still inside the gate.
    detections.push(detection(class, point![6.0, 0.0]));
    let result = case.associate(&detections).unwrap();
    assert_eq!(result.associations.len(), 5);
    assert_eq!(result.associations[0].detection, detections[0].pixel);
}

#[test]
fn ungated_rows_preserve_consensus_across_the_five_six_boundary() {
    let class = RobocupObjectLabel::LSpot;
    let mut case = MatchingCase::new(0.0);
    let mut detections = vec![detection(class, point![-30.0, 0.0])];
    for row in 0..4 {
        let pixel = point![30.0 * row as f32, 0.0];
        case.predict(class, row, pixel, Matrix2x6::zeros());
        detections.push(detection(class, pixel));
    }
    detections.push(detection(class, point![150.0, 0.0]));
    for n in [5, 6] {
        case.parameters.global_localizer.min_inliers = 3;
        let result = case.associate(&detections[..n]).unwrap();
        assert_eq!(result.associations.len(), 4);
        assert_eq!(result.associations[0].detection, detections[1].pixel);
        case.parameters.global_localizer.min_inliers = 5;
        assert!(case.associate(&detections[..n]).is_none());
    }

    // Six gated rows exercise marginal assignment with the leading outlier.
    case.predict(class, 4, detections[5].pixel, Matrix2x6::zeros());
    detections.push(detection(class, point![180.0, 0.0]));
    case.predict(class, 5, detections[6].pixel, Matrix2x6::zeros());
    let result = case.associate(&detections).unwrap();
    assert_eq!(result.associations.len(), 6);
    for (association, detection) in result.associations.iter().zip(&detections[1..]) {
        assert_eq!(association.detection, detection.pixel);
    }
}

#[test]
fn joint_assignments_require_distinct_landmarks() {
    let class = RobocupObjectLabel::LSpot;
    for n in 3..=5 {
        let mut case = MatchingCase::new(0.0);
        let mut detections = (0..n - 1)
            .map(|row| detection(class, point![20.0 * row as f32, 0.0]))
            .collect::<Vec<_>>();
        for (row, feature) in detections.iter().enumerate() {
            case.predict(class, row, feature.pixel, Matrix2x6::zeros());
        }
        // Each row allows one ID, but the last two need the same ID.
        let mut duplicate = detections[n - 2];
        duplicate.pixel = point![duplicate.pixel.x() + 2.0, 0.0];
        detections.push(duplicate);
        assert!(case.associate(&detections).is_none(), "n={n}");
    }
}

#[test]
fn four_and_five_shared_features_resolve_repeated_class_neighbors_not_coherent_rivals() {
    let class = RobocupObjectLabel::LSpot;
    for n in [4, 5] {
        let mut case = MatchingCase::new(10000.0);
        let detections = (0..n)
            .map(|row| detection(class, point![40.0 * row as f32, 100.0]))
            .collect::<Vec<_>>();
        for (row, feature) in detections.iter().enumerate() {
            case.predict(class, row, feature.pixel, Matrix2x6::identity());
            case.predict(
                class,
                n + row,
                point![
                    feature.pixel.x() + [8.0, -8.0, 16.0, -16.0, 24.0][row],
                    feature.pixel.y()
                ],
                Matrix2x6::identity(),
            );
        }
        let gates = case.gates(&detections);
        assert!(
            gates.rows().into_iter().all(|row| row
                .iter()
                .filter(|score| score.is_finite())
                .count()
                == 2 * n)
        );
        let result = case.associate(&detections).unwrap();
        assert_eq!(result.associations.len(), n);
        for (row, association) in result.associations.iter().enumerate() {
            assert_eq!(association.detection, detections[row].pixel);
            assert_eq!(
                association.field_point.xy(),
                case.map.landmarks[case.map.landmarks_for_class(class)[row]].xy
            );
        }
        for (row, feature) in detections.iter().enumerate() {
            case.predict(
                class,
                n + row,
                point![feature.pixel.x() + 8.0, feature.pixel.y()],
                Matrix2x6::identity(),
            );
        }
        assert!(case.associate(&detections).is_none(), "n={n}");
    }
}

#[test]
fn joint_work_exhaustion_after_a_winner_rejects_until_every_rival_is_scored() {
    let class = RobocupObjectLabel::LSpot;
    for n in 3..=5 {
        let mut case = MatchingCase::new(0.0);
        let detections = (0..n)
            .map(|row| detection(class, point![20.0 * row as f32, 0.0]))
            .collect::<Vec<_>>();
        for (row, feature) in detections.iter().enumerate() {
            case.predict(class, row, feature.pixel, Matrix2x6::zeros());
        }
        case.parameters.global_localizer.max_work = n;
        assert_eq!(case.associate(&detections).unwrap().associations.len(), n);
        case.predict(
            class,
            n,
            point![detections[n - 1].pixel.x() + 4.0, 0.0],
            Matrix2x6::zeros(),
        );
        // After n attempts we have the winner but one last candidate remains.
        assert!(case.associate(&detections).is_none());
        case.parameters.global_localizer.max_work = n + 1;
        assert_eq!(case.associate(&detections).unwrap().associations.len(), n);
        // A NaN in that alternative must invalidate the earlier winner.
        case.predictions[case.map.landmarks_for_class(class)[n]]
            .as_mut()
            .unwrap()
            .jacobian[(0, 0)] = f64::NAN;
        assert!(case.associate(&detections).is_none());
    }
}

#[test]
fn five_feature_dense_budget_cannot_return_an_early_unique_winner() {
    let map = map();
    let noise = PredictionNoise {
        pose: Matrix6::identity() * 10000.0,
        pixel_variance: 4.0,
    };
    let class = RobocupObjectLabel::LSpot;
    let ids = map.landmarks_for_class(class);
    let detections = [0.0, 40.0, 80.0, 120.0, 160.0].map(|x| detection(class, point![x, 0.0]));
    let mut predictions = vec![None; map.landmarks.len()];
    for (&column, x) in ids.iter().zip([
        0.0, 40.0, 80.0, 120.0, 160.0, 17.0, 68.0, 111.0, 145.0, 206.0, 251.0, 299.0,
    ]) {
        predictions[column] = Some(prediction(point![x, 0.0], Matrix2x6::identity(), &noise));
    }
    let mut parameters = parameters();
    let gates = prediction_log_likelihoods(
        &detections,
        &map,
        &predictions,
        parameters.global_localizer.mahalanobis_gate,
    )
    .unwrap();
    assert!(
        gates
            .rows()
            .into_iter()
            .all(|row| row.iter().filter(|score| score.is_finite()).count() == 12)
    );
    // Count duplicate IDs too: 12 + 12*12 + 12P2*12 + 12P3*12 + 12P4*12 attempts. The first
    // complete assignment wins, but we must score all 95,040 to know it's unique.
    for budget in [100_000, 160_139, 160_140] {
        parameters.global_localizer.max_work = budget;
        let result = match_predictions(&detections, &map, &predictions, &noise, &parameters);
        assert_eq!(
            matches!(result, Err(Exhausted)),
            budget < 160_140,
            "budget={budget}"
        );
        if budget == 160_140 {
            let result = result.unwrap();
            for (row, association) in result.associations.iter().enumerate() {
                assert_eq!(association.field_point.xy(), map.landmarks[ids[row]].xy);
            }
        }
    }
}

#[test]
fn single_prior_covariance_matches_finite_differences() {
    use nalgebra::{Matrix2x6, Translation3, UnitQuaternion, vector};

    let pose = |translation: [f32; 3], angles: [f32; 3]| {
        nalgebra::Isometry3::from_parts(
            Translation3::from(Vector3::from(translation)),
            UnitQuaternion::from_euler_angles(angles[0], angles[1], angles[2]),
        )
    };
    let local = pose([-1.0, 0.5, 0.7], [0.1, -0.15, 0.6]);
    let alignment = pose([0.7, -0.2, 0.0], [0.0, 0.0, 0.5]);
    let field_pose = alignment * local;
    let factor = Matrix6::from_fn(|r, c| {
        if r == c {
            0.02 + r as f32 * 0.005
        } else if c < r {
            0.01 * (r + c + 1) as f32 / 6.0
        } else {
            0.0
        }
    });
    let covariance = factor * factor.transpose();
    let robot_to_camera = Isometry3::wrap(pose([0.15, 0.07, 0.08], [3.0, 0.05, -0.1]).inverse());
    let intrinsic = Pinhole::new(vector![430.0, 520.0], point![320.0, 240.0]);
    let point = point![0.5, -0.3, 0.0];
    let parameters = parameters();
    let floor = covariance_floor(Isometry3::wrap(field_pose.cast()), &parameters);
    let noise = PredictionNoise {
        pose: covariance.cast::<f64>() + floor,
        pixel_variance: 2.3_f64.powi(2),
    };
    let projected = project_landmark(
        Isometry3::<Robot, Field>::wrap(field_pose).inverse() * point,
        &CameraMatrix::new(robot_to_camera, intrinsic),
        &noise,
    )
    .unwrap();
    let pixel = projected.pixel;
    let actual = projected.covariance;
    let project = |pose: nalgebra::Isometry3<f64>| {
        let p = robot_to_camera.inner.cast::<f64>() * pose.inverse() * point.inner.cast::<f64>();
        vector![430.0 * p.x / p.z + 320.0, 520.0 * p.y / p.z + 240.0]
    };
    let jacobian = Matrix2x6::<f64>::from_columns(&std::array::from_fn::<_, 6, _>(|axis| {
        let sample = |step| {
            let mut tangent = Vector3::<f64>::zeros();
            tangent[axis % 3] = step;
            let perturbation = if axis < 3 {
                nalgebra::Isometry3::rotation(tangent)
            } else {
                nalgebra::Isometry3::translation(tangent.x, tangent.y, tangent.z)
            };
            project(field_pose.cast::<f64>() * perturbation)
        };
        (sample(1.0e-5) - sample(-1.0e-5)) / 2.0e-5
    }));
    assert!((projected.jacobian - jacobian).norm() < projected.jacobian.norm() * 0.0002);
    let expected =
        jacobian * noise.pose * jacobian.transpose() + Matrix2::identity() * noise.pixel_variance;
    assert!(
        (pixel.coords().inner - project(field_pose.cast::<f64>()).cast::<f32>()).norm() < 0.001
    );
    assert!(
        (actual - expected).norm() < expected.norm() * 0.0002,
        "actual {actual}, expected {expected}"
    );
    let without_correlations =
        jacobian * Matrix6::from_diagonal(&noise.pose.diagonal()) * jacobian.transpose()
            + Matrix2::identity() * noise.pixel_variance;
    assert!((actual - without_correlations).norm() > expected.norm() * 0.01);
}

#[test]
fn assignment_is_one_to_one_and_rejects_near_tied_rematching() {
    let mut benefits = array![
        [0.9, 0.8, 0.0, 0.0, 0.0, 0.0],
        [0.89, 0.1, 0.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.9, 0.0, 0.0, 0.0],
    ];
    let pairs = unique_assignment(&mut benefits, 3, 1.05).unwrap();
    assert_eq!(pairs, vec![(0, 1), (1, 0), (2, 2)]);
    benefits[(1, 1)] = 0.8;
    assert!(unique_assignment(&mut benefits, 3, 1.05).is_none());
    benefits[(0, 1)] = 0.0;
    assert_eq!(
        unique_assignment(&mut benefits, 3, 1.05).unwrap(),
        vec![(0, 0), (1, 1), (2, 2)]
    );
}
