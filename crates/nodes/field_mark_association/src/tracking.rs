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
