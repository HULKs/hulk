//! Lie group exponentials and tangent maps. Twists store rotation before translation.

use nalgebra::{Isometry3, Matrix3, Matrix6, UnitQuaternion, Vector3, Vector6};

pub(super) fn exp(step: &Vector6<f64>) -> Isometry3<f64> {
    let omega = step.fixed_rows::<3>(0).into_owned();
    let translation = step.fixed_rows::<3>(3).into_owned();
    let angle_squared = omega.norm_squared();
    let (b, c) = coefficients(angle_squared);
    let cross = omega.cross(&translation);
    let translation = translation + cross * b + omega.cross(&cross) * c;
    let rotation = UnitQuaternion::from_scaled_axis(omega);
    Isometry3::from_parts(translation.into(), rotation)
}

pub(super) fn adjoint(pose: &Isometry3<f64>) -> Matrix6<f64> {
    let rotation = pose.rotation.to_rotation_matrix().into_inner();
    assemble(rotation, pose.translation.vector.cross_matrix() * rotation)
}

pub(super) fn rotation_right_jacobian(angle: Vector3<f64>) -> Matrix3<f64> {
    let (b, c) = coefficients(angle.norm_squared());
    let cross = angle.cross_matrix();
    Matrix3::identity() - b * cross + c * cross * cross
}

pub(super) fn right_jacobian(step: &Vector6<f64>) -> Matrix6<f64> {
    let omega = step.fixed_rows::<3>(0).into_owned();
    let translation = step.fixed_rows::<3>(3).into_owned();
    let t = omega.norm_squared();
    let (b, c) = coefficients(t);
    // Use series expansions for B′(θ)/θ and C′(θ)/θ to avoid cancellation near zero.
    let (db, dc) = if t < 0.25 {
        (
            -1.0 / 12.0
                + t * (1.0 / 180.0 + t * (-1.0 / 6720.0 + t * (1.0 / 453600.0 - t / 47900160.0))),
            -1.0 / 60.0
                + t * (1.0 / 1260.0
                    + t * (-1.0 / 60480.0 + t * (1.0 / 4989600.0 - t / 622702080.0))),
        )
    } else {
        ((1.0 - t * c - 2.0 * b) / t, (b - 3.0 * c) / t)
    };
    let skew = omega.cross_matrix();
    let skew_squared = skew * skew;
    let diagonal = Matrix3::identity() - skew * b + skew_squared * c;
    let rotation_inverse = Matrix3::identity() - skew * (1.0 - t * c) + skew_squared * b;
    let cross = omega.cross(&translation);
    let derivative = -translation.cross_matrix() * b
        + (omega * translation.transpose() + Matrix3::identity() * omega.dot(&translation)
            - translation * omega.transpose() * 2.0)
            * c
        + (cross * db + omega.cross(&cross) * dc) * omega.transpose();
    assemble(diagonal, rotation_inverse * derivative)
}

pub(super) fn rotation_right_jacobian_inverse(omega: Vector3<f64>) -> Matrix3<f64> {
    let t = omega.norm_squared();
    let d = if t < 0.25 {
        1.0 / 12.0
            + t * (1.0 / 720.0
                + t * (1.0 / 30240.0
                    + t * (1.0 / 1209600.0
                        + t * (1.0 / 47900160.0 + t * (691.0 / 1307674368000.0)))))
    } else {
        let half = t.sqrt() * 0.5;
        (1.0 - half / half.tan()) / t
    };
    let skew = omega.cross_matrix();
    Matrix3::identity() + skew * 0.5 + skew * skew * d
}

/// B = (1 - cos θ)/θ² and C = (θ - sin θ)/θ³.
fn coefficients(t: f64) -> (f64, f64) {
    if t < 0.25 {
        (
            0.5 + t
                * (-1.0 / 24.0
                    + t * (1.0 / 720.0
                        + t * (-1.0 / 40320.0 + t * (1.0 / 3628800.0 - t / 479001600.0)))),
            1.0 / 6.0
                + t * (-1.0 / 120.0
                    + t * (1.0 / 5040.0
                        + t * (-1.0 / 362880.0 + t * (1.0 / 39916800.0 - t / 6227020800.0)))),
        )
    } else {
        let angle = t.sqrt();
        let half_sinc = (angle * 0.5).sin() / angle;
        (2.0 * half_sinc * half_sinc, (1.0 - angle.sin() / angle) / t)
    }
}

fn assemble(rotation: Matrix3<f64>, coupling: Matrix3<f64>) -> Matrix6<f64> {
    let mut result = Matrix6::zeros();
    result.fixed_view_mut::<3, 3>(0, 0).copy_from(&rotation);
    result.fixed_view_mut::<3, 3>(3, 3).copy_from(&rotation);
    result.fixed_view_mut::<3, 3>(3, 0).copy_from(&coupling);
    result
}
