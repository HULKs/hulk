use coordinate_systems::{Camera, Field, Pixel, Robot};
use linear_algebra::{Isometry3, Point2, Point3};
use nalgebra::{
    Matrix2, Matrix2x3, Matrix2x6, Matrix3, Matrix3x6, Matrix6, SMatrix, SVector, Vector3,
};
use ndarray::Array2;
use projection::intrinsic::Intrinsic;
use types::visual_localization::{FieldMarkAssociation, VisualAssociationSource};

use crate::{
    AssociationInput, AssociationResult, FieldMarkAssociationParameters,
    TrackingAssociationParameters, api::PreparedAssociation, assignment::unique_assignment,
    features::FilteredDetection, map::LandmarkMap,
};

const COVARIANCE_SYMMETRY_TOLERANCE: f32 = 1.0e-5;
const COVARIANCE_PSD_TOLERANCE: f32 = 1.0e-6;

#[derive(Clone, Copy)]
struct Prediction {
    pixel: Point2<Pixel>,
    covariance: Matrix2<f64>,
    jacobian: Matrix2x6<f64>,
}

struct PredictionNoise {
    pose: Matrix6<f64>,
    pixel_variance: f64,
}

pub(crate) fn associate(
    input: AssociationInput<'_>,
    parameters: &FieldMarkAssociationParameters,
    prepared: &PreparedAssociation,
) -> Option<AssociationResult> {
    let estimate = input.tracking?;
    if prepared.detections.is_empty()
        || !input.camera_intrinsic.is_valid()
        || !input
            .robot_to_camera
            .inner
            .to_homogeneous()
            .iter()
            .all(|x| x.is_finite())
        || !estimate
            .pose
            .inner
            .to_homogeneous()
            .iter()
            .all(|x| x.is_finite())
        || !valid_covariance(estimate.covariance, parameters.tracking)
    {
        return None;
    }
    let config = parameters.global_localizer;
    let noise = PredictionNoise {
        pose: estimate.covariance + covariance_floor(estimate.pose, parameters),
        pixel_variance: f64::from(config.detection_pixel_sigma).powi(2),
    };
    let field_to_robot = Isometry3::<Robot, Field>::wrap(estimate.pose.inner.cast()).inverse();
    let predictions = prepared
        .map
        .landmarks
        .iter()
        .map(|point| {
            project_landmark(
                field_to_robot * point.xy.extend(0.0),
                input.robot_to_camera,
                input.camera_intrinsic,
                &noise,
            )
        })
        .collect::<Vec<_>>();
    match_predictions(
        &prepared.detections,
        &prepared.map,
        &predictions,
        &noise,
        parameters,
    )
}

fn valid_covariance(covariance: Matrix6<f64>, parameters: TrackingAssociationParameters) -> bool {
    if !covariance.iter().all(|x| x.is_finite())
        || (covariance - covariance.transpose()).amax() > f64::from(COVARIANCE_SYMMETRY_TOLERANCE)
    {
        return false;
    }
    covariance
        .try_symmetric_eigen(f64::EPSILON, parameters.covariance_eigen_max_iterations)
        .is_some_and(|eigen| {
            eigen
                .eigenvalues
                .iter()
                .all(|value| value.is_finite() && *value >= -f64::from(COVARIANCE_PSD_TOLERANCE))
        })
}

fn covariance_floor(
    robot_to_field: Isometry3<Robot, Field, f64>,
    parameters: &FieldMarkAssociationParameters,
) -> Matrix6<f64> {
    let config = parameters.global_localizer;
    // Equal horizontal noise floors make the result independent of Local → Field yaw.
    let field_to_robot = robot_to_field.inner.rotation.inverse().to_rotation_matrix();
    let rotation_noise = Matrix3::from_diagonal(&Vector3::new(
        f64::from(config.imu_tilt_sigma).powi(2),
        f64::from(config.imu_tilt_sigma).powi(2),
        0.0,
    ));
    let translation_noise = Matrix3::from_diagonal(&Vector3::new(
        0.0,
        0.0,
        f64::from(config.height_sigma).powi(2),
    ));
    let mut current_covariance = Matrix6::zeros();
    current_covariance.fixed_view_mut::<3, 3>(0, 0).copy_from(
        &(field_to_robot.matrix() * rotation_noise * field_to_robot.matrix().transpose()),
    );
    current_covariance.fixed_view_mut::<3, 3>(3, 3).copy_from(
        &(field_to_robot.matrix() * translation_noise * field_to_robot.matrix().transpose()),
    );
    current_covariance
}

fn match_predictions(
    detections: &[FilteredDetection],
    map: &LandmarkMap,
    predictions: &[Option<Prediction>],
    noise: &PredictionNoise,
    parameters: &FieldMarkAssociationParameters,
) -> Option<AssociationResult> {
    let log_likelihoods = prediction_log_likelihoods(
        detections,
        map,
        predictions,
        parameters.global_localizer.mahalanobis_gate,
    )?;
    let pairs = match detections.len() {
        1 => joint_assignment::<2>(detections, predictions, &log_likelihoods, noise, parameters),
        2 => joint_assignment::<4>(detections, predictions, &log_likelihoods, noise, parameters),
        3 => joint_assignment::<6>(detections, predictions, &log_likelihoods, noise, parameters),
        4 => joint_assignment::<8>(detections, predictions, &log_likelihoods, noise, parameters),
        5 => joint_assignment::<10>(detections, predictions, &log_likelihoods, noise, parameters),
        _ => {
            // Marginal scores limit search time; row normalization bounds the weights.
            let mut benefits = log_likelihoods;
            let m = map.landmarks.len();
            for (row, (_, _, detection)) in detections.iter().enumerate() {
                let maximum = benefits
                    .row(row)
                    .iter()
                    .take(m)
                    .copied()
                    .fold(f32::NEG_INFINITY, f32::max);
                for column in 0..benefits.ncols() {
                    let likelihood = benefits[(row, column)];
                    benefits[(row, column)] = if column < m && likelihood.is_finite() {
                        detection.confidence * (likelihood - maximum).exp()
                    } else {
                        0.0
                    };
                }
            }
            unique_assignment(
                &mut benefits,
                map.landmarks.len(),
                parameters.tracking.score_ratio,
            )
        }
    }?;
    certify(detections, map, predictions, &pairs, parameters)
}

fn prediction_log_likelihoods(
    detections: &[FilteredDetection],
    map: &LandmarkMap,
    predictions: &[Option<Prediction>],
    mahalanobis_gate: f32,
) -> Option<Array2<f32>> {
    let n = detections.len();
    let m = map.landmarks.len();
    // After normalization the extra n columns let detections go unmatched at zero benefit.
    let mut log_likelihoods = Array2::from_elem((n, m + n), f32::NEG_INFINITY);
    for (landmark, prediction) in predictions.iter().enumerate() {
        let Some(prediction) = prediction else {
            continue;
        };
        let cholesky = prediction.covariance.cholesky()?;
        let log_determinant = 2.0 * cholesky.l().diagonal().iter().map(|x| x.ln()).sum::<f64>();
        let information = cholesky.inverse();
        for (row, (_, _, detection)) in detections
            .iter()
            .enumerate()
            .filter(|(_, (_, class, _))| *class == map.landmarks[landmark].class)
        {
            let error = (prediction.pixel - detection.pixel).inner.cast::<f64>();
            let mahalanobis = error.dot(&(information * error));
            // Score distant alternatives before applying the output distance limit.
            if (0.0..f64::from(mahalanobis_gate)).contains(&mahalanobis) {
                log_likelihoods[(row, landmark)] = (-0.5 * (mahalanobis + log_determinant)) as f32;
            }
        }
    }
    Some(log_likelihoods)
}

fn joint_assignment<const D: usize>(
    detections: &[FilteredDetection],
    predictions: &[Option<Prediction>],
    gated: &Array2<f32>,
    noise: &PredictionNoise,
    parameters: &FieldMarkAssociationParameters,
) -> Option<Vec<(usize, usize)>> {
    let n = detections.len();
    debug_assert_eq!(D, 2 * n);
    if detections
        .iter()
        .any(|(_, _, detection)| detection.confidence == 0.0)
    {
        return None;
    }
    let candidates = (0..n)
        .map(|row| {
            (0..predictions.len())
                .filter(|&column| gated[(row, column)].is_finite())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    if candidates.iter().any(Vec::is_empty) {
        return None;
    }
    let mut best = None;
    let mut best_score = f64::NEG_INFINITY;
    let mut rival_score = f64::NEG_INFINITY;
    let mut best_error = f64::INFINITY;
    let mut remaining_work = parameters.global_localizer.max_work;
    let mut columns = [0; 5];
    let mut next_candidate_index = [0; 5];
    let mut depth = 0;
    // Only columns[..depth] and the matching covariance block belong to this path. Each level
    // remembers which candidate to try next when we backtrack.
    let mut covariance = SMatrix::<f64, D, D>::zeros();
    let mut error = SVector::<f64, D>::zeros();
    // Count every step of the depth-first search, including attempts to reuse an ID.
    // Each complete assignment costs one solve (at most 10×10). If the budget runs out,
    // reject the frame even if we already found a match.
    loop {
        if next_candidate_index[depth] == candidates[depth].len() {
            if depth == 0 {
                break;
            }
            next_candidate_index[depth] = 0;
            depth -= 1;
            continue;
        }
        remaining_work = remaining_work.checked_sub(1)?;
        let column = candidates[depth][next_candidate_index[depth]];
        next_candidate_index[depth] += 1;
        if columns[..depth].contains(&column) {
            continue;
        }
        columns[depth] = column;
        let prediction = predictions[column]?;
        let projected_covariance = prediction.jacobian * noise.pose;
        // Backtracking preserves the covariance of the shared prefix. Fill just the new row and
        // column using C_ij = J_i (P + Q) J_j^T and add pixel noise on the diagonal blocks. We
        // still score every distinct assignment that passes the gates.
        for (row, &other) in columns[..depth].iter().enumerate() {
            let other = predictions[other]?;
            let block = projected_covariance * other.jacobian.transpose();
            covariance
                .fixed_view_mut::<2, 2>(2 * depth, 2 * row)
                .copy_from(&block);
            covariance
                .fixed_view_mut::<2, 2>(2 * row, 2 * depth)
                .copy_from(&block.transpose());
        }
        covariance
            .fixed_view_mut::<2, 2>(2 * depth, 2 * depth)
            .copy_from(&prediction.covariance);
        error.fixed_rows_mut::<2>(2 * depth).copy_from(
            &(prediction.pixel - detections[depth].2.pixel)
                .inner
                .cast::<f64>(),
        );
        if depth + 1 < n {
            depth += 1;
            continue;
        }
        // Use f64 so the pixel noise floor survives cancellation between large shared errors.
        // If we can't score an alternative, we can't rule it out.
        let cholesky = covariance.cholesky()?;
        let mahalanobis = error.dot(&cholesky.solve(&error));
        let log_determinant = 2.0 * cholesky.l().diagonal().iter().map(|x| x.ln()).sum::<f64>();
        let score = -0.5 * (mahalanobis + log_determinant);
        if !score.is_finite() || mahalanobis < 0.0 {
            return None;
        }
        // Confidence and the Gaussian normalizer cancel when comparing full assignments.
        if score > best_score {
            rival_score = best_score;
            best_score = score;
            best_error = mahalanobis;
            best = Some(columns);
        } else {
            rival_score = rival_score.max(score);
        }
    }
    let best = best?;
    // Also check the full 2n-dimensional residual at the 2D gate's tail probability. Leave the
    // individual gates and candidate scores unchanged.
    let joint_gate = joint_mahalanobis_gate(parameters.global_localizer.mahalanobis_gate, n);
    if best_error >= joint_gate
        || best_score - rival_score <= f64::from(parameters.tracking.score_ratio).ln()
    {
        return None;
    }
    Some(best[..n].iter().copied().enumerate().collect())
}

fn joint_mahalanobis_gate(marginal_gate: f32, features: usize) -> f64 {
    let gate = f64::from(marginal_gate);
    debug_assert!((1..=5).contains(&features));
    if features == 1 {
        return gate;
    }
    // For two degrees of freedom, P(χ² > g) = exp(-g/2). With n marks we fit no parameters, so we
    // use 2n degrees of freedom: log P(χ² > x) = -x/2 + ln(sum_{k=0}^{n-1} (x/2)^k/k!).
    let log_tail = |x: f64| {
        let half = x / 2.0;
        if half < 1.0 {
            // Near zero the terms above cancel. Compute the lower tail instead: CDF = exp(-x/2) *
            // sum_{k=n}^{infinity} (x/2)^k/k!, then take log1p(-CDF).
            let mut term = 1.0;
            for k in 1..=features {
                term *= half / k as f64;
            }
            let mut sum = term;
            for k in features + 1..=features + 32 {
                term *= half / k as f64;
                sum += term;
            }
            (-(sum * (-half).exp())).ln_1p()
        } else {
            let mut term = 1.0;
            let mut sum = term;
            for k in 1..features {
                term *= half / k as f64;
                sum += term;
            }
            sum.ln() - half
        }
    };
    let mut lower = gate;
    // Laurent–Massart gives P(χ²(2n) > 2n + 2√(ng) + g) ≤ exp(-g/2).
    // This bounds the search interval. Bisection finds the actual cutoff.
    let mut upper = gate + 2.0 * (features as f64 * gate).sqrt() + 2.0 * features as f64;
    for _ in 0..128 {
        let midpoint = lower + (upper - lower) / 2.0;
        if midpoint == lower || midpoint == upper {
            break;
        }
        if log_tail(midpoint) > -gate / 2.0 {
            lower = midpoint;
        } else {
            upper = midpoint;
        }
    }
    // Round down so floating-point error cannot widen the gate.
    lower
}

fn certify(
    detections: &[FilteredDetection],
    map: &LandmarkMap,
    predictions: &[Option<Prediction>],
    pairs: &[(usize, usize)],
    parameters: &FieldMarkAssociationParameters,
) -> Option<AssociationResult> {
    let config = parameters.global_localizer;
    let tracking = parameters.tracking;
    if pairs.len() < config.min_inliers.min(detections.len())
        || pairs.iter().any(|&(row, column)| {
            predictions[column].is_none_or(|prediction| {
                (prediction.pixel - detections[row].2.pixel)
                    .inner
                    .norm_squared()
                    > tracking.max_pixel_distance.powi(2)
            })
        })
    {
        return None;
    }
    Some(AssociationResult {
        associations: pairs
            .iter()
            .map(|&(row, column)| FieldMarkAssociation {
                detection: detections[row].2.pixel,
                field_point: map.landmarks[column].xy.extend(0.0),
            })
            .collect(),
        source: VisualAssociationSource::Tracking,
        // GlobalLocalizationDebug expects metres, but tracking residuals are in pixels.
        debug: None,
    })
}

fn project_landmark(
    point_robot: Point3<Robot>,
    robot_to_camera: Isometry3<Robot, Camera>,
    intrinsic: Intrinsic,
    noise: &PredictionNoise,
) -> Option<Prediction> {
    let camera = robot_to_camera * point_robot;
    if camera.z() <= 0.0 || !camera.coords().inner.iter().all(|x| x.is_finite()) {
        return None;
    }
    let pixel = intrinsic.project(camera.coords());
    let projection = Matrix2x3::new(
        intrinsic.focals.x / camera.z(),
        0.0,
        -intrinsic.focals.x * camera.x() / camera.z().powi(2),
        0.0,
        intrinsic.focals.y / camera.z(),
        -intrinsic.focals.y * camera.y() / camera.z().powi(2),
    );
    let inverse_point = |p: Vector3<f32>| {
        Matrix3x6::from_columns(&[
            p.cross(&Vector3::x()),
            p.cross(&Vector3::y()),
            p.cross(&Vector3::z()),
            -Vector3::x(),
            -Vector3::y(),
            -Vector3::z(),
        ])
    };
    // For a right-local pose error, J_camera = R_rc [skew(point_robot), -I].
    let jacobian = projection
        * robot_to_camera.inner.rotation.to_rotation_matrix().matrix()
        * inverse_point(point_robot.coords().inner);
    let jacobian = jacobian.cast::<f64>();
    let covariance =
        jacobian * noise.pose * jacobian.transpose() + Matrix2::identity() * noise.pixel_variance;
    (pixel.coords().inner.iter().all(|x| x.is_finite()) && covariance.iter().all(|x| x.is_finite()))
        .then_some(Prediction {
            pixel,
            covariance,
            jacobian,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{global_config, parameters};
    use crate::{DetectedVisualFeature, DetectedVisualFeatures, features::filter_detections};
    use linear_algebra::point;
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
    }

    fn detection(class: RobocupObjectLabel, pixel: Point2<Pixel>) -> FilteredDetection {
        (
            0,
            class,
            DetectedVisualFeature {
                pixel,
                confidence: 0.95,
            },
        )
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
        }

        fn gates(&self, detections: &[FilteredDetection]) -> Array2<f32> {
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
        // exp(-g/2) rounds to one here. The small-CDF branch must still find a positive quantile.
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
                for (row, (_, _, detection)) in detections.iter().enumerate() {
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
        // Its Mahalanobis error (0.02) is smaller than the correct match's (0.5), solely
        // because of its enormous covariance. Gaussian uncertainty volume must penalize it.
        case.predict(
            RobocupObjectLabel::LSpot,
            1,
            point![10100.0, 10100.0],
            Matrix2x6::identity() * 1.0e5,
        );
        let result = case.associate(&detections).unwrap();
        assert_eq!(result.associations.len(), 3);
        for (association, (_, class, feature)) in result.associations.iter().zip(detections) {
            assert_eq!(association.detection, feature.pixel);
            assert_eq!(
                association.field_point.xy(),
                case.map.landmarks[case.map.landmarks_for_class(class)[0]].xy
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
        for (row, &(_, class, feature)) in detections.iter().enumerate() {
            case.predict(class, 0, feature.pixel, Matrix2x6::identity());
            case.predict(
                class,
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

        // Now an entire rival triple has the same shared shift: geometry cannot disambiguate it.
        for &(_, class, feature) in &detections {
            case.predict(
                class,
                1,
                point![feature.pixel.x() + 8.0, feature.pixel.y()],
                Matrix2x6::identity(),
            );
        }
        assert!(case.associate(&detections).is_none());

        // For a common 8-pixel x shift, delta log L = (3 * 8^2) / (2 * (4 + 3 * 10000)).
        let score_ratio = case.parameters.tracking.score_ratio;
        case.parameters.tracking.score_ratio = 1.002;
        assert!(case.associate(&detections).is_some());
        case.parameters.tracking.score_ratio = 1.004;
        assert!(case.associate(&detections).is_none());
        case.parameters.tracking.score_ratio = score_ratio;

        // Rivals beyond the output ceiling still veto; removing them would falsely certify.
        for &(_, class, feature) in &detections {
            for (index, shift) in [-79.0, 81.0].into_iter().enumerate() {
                case.predict(
                    class,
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
        zero_confidence[0].2.confidence = 0.0;
        assert!(case.associate(&zero_confidence).is_none());

        // A unique triple with mutually inconsistent errors must not pass on likelihood gap alone.
        let class = classes[0];
        case.predictions[case.map.landmarks_for_class(class)[0]]
            .as_mut()
            .unwrap()
            .pixel = detections[0].2.pixel;
        assert!(case.associate(&detections).is_none());
    }

    #[test]
    fn joint_assignments_require_distinct_landmarks() {
        let class = RobocupObjectLabel::LSpot;
        for n in 3..=5 {
            let mut case = MatchingCase::new(0.0);
            let mut detections = (0..n - 1)
                .map(|row| detection(class, point![20.0 * row as f32, 0.0]))
                .collect::<Vec<_>>();
            for (row, &(_, _, feature)) in detections.iter().enumerate() {
                case.predict(class, row, feature.pixel, Matrix2x6::zeros());
            }
            // Every row has exactly one gated ID, but the last two rows need the same one.
            let mut duplicate = detections[n - 2];
            duplicate.2.pixel = point![duplicate.2.pixel.x() + 2.0, 0.0];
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
            for (row, &(_, _, feature)) in detections.iter().enumerate() {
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
                assert_eq!(association.detection, detections[row].2.pixel);
                assert_eq!(
                    association.field_point.xy(),
                    case.map.landmarks[case.map.landmarks_for_class(class)[row]].xy
                );
            }
            for (row, &(_, _, feature)) in detections.iter().enumerate() {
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
}
