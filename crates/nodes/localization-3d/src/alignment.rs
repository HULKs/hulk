use coordinate_systems::{Field, Robot};
use field_mark_association::ground_alignment::{GravityCamera, fit_ground_similarity};
use itertools::Itertools;
use linear_algebra::{Isometry3, Orientation2};
use nalgebra::{Translation3, UnitQuaternion, Vector3};
use types::localization::HeadingConstraint;
use types::visual_localization::{
    FieldMarkAssociation, VisualAssociationSource, VisualLocalizationFrame,
};

use crate::parameters::VisualParameters;

/// The marks must span more than one line. They can come from different exposures.
pub(super) fn informative_landmarks(
    associations: &[FieldMarkAssociation],
    parameters: &VisualParameters,
) -> bool {
    associations
        .iter()
        .map(|a| a.field_point.inner.coords.xy().cast::<f64>())
        .tuple_combinations()
        .any(|(origin, a, b)| {
            let u = a - origin;
            let v = b - origin;
            (u.x * v.y - u.y * v.x).abs() > f64::from(parameters.min_landmark_separation_m).powi(2)
        })
}

pub(super) fn valid_visual_frame(
    frame: &VisualLocalizationFrame,
    parameters: &VisualParameters,
) -> bool {
    let associations = &frame.associations;
    let minimum = if frame.source == VisualAssociationSource::Tracking {
        1
    } else {
        parameters.min_associations
    };
    if !(minimum..=parameters.max_associations).contains(&associations.len())
        || !frame.camera_intrinsic.is_valid()
        || !frame
            .robot_to_camera
            .inner
            .to_homogeneous()
            .iter()
            .all(|v| v.is_finite())
    {
        return false;
    }
    if associations.iter().any(|a| {
        a.detection
            .inner
            .iter()
            .chain(a.field_point.inner.iter())
            .any(|v| !v.is_finite())
    }) {
        return false;
    }
    associations.iter().tuple_combinations().all(|(a, b)| {
        (a.detection.inner.cast::<f64>() - b.detection.inner.cast::<f64>()).norm()
            > f64::from(parameters.min_detection_separation_px)
            && (a.field_point.inner.cast::<f64>() - b.field_point.inner.cast::<f64>()).norm()
                > f64::from(parameters.min_landmark_separation_m)
    })
}

fn reprojection_rms(
    frame: &VisualLocalizationFrame,
    pose: Isometry3<Robot, Field, f64>,
    parameters: &VisualParameters,
) -> Option<f64> {
    let field_to_camera = frame.robot_to_camera.inner.cast::<f64>() * pose.inner.inverse();
    let focals = frame.camera_intrinsic.focals.cast::<f64>();
    let center = frame
        .camera_intrinsic
        .optical_center
        .inner
        .coords
        .cast::<f64>();
    let mut squared = 0.0;
    for observation in &frame.associations {
        let point = field_to_camera * observation.field_point.inner.cast::<f64>();
        if point.z <= parameters.min_reprojection_depth {
            return None;
        }
        let pixel = focals.component_mul(&point.coords.xy()) / point.z + center;
        squared += (pixel - observation.detection.inner.coords.cast::<f64>()).norm_squared();
    }
    let rms = (squared / frame.associations.len() as f64).sqrt();
    rms.is_finite().then_some(rms)
}

pub(super) fn reprojects(
    frame: &VisualLocalizationFrame,
    pose: Isometry3<Robot, Field, f64>,
    parameters: &VisualParameters,
) -> bool {
    reprojection_rms(frame, pose, parameters).is_some_and(|rms| rms <= parameters.max_rms_px)
}

/// Fit camera height and field pose from IMU tilt and bearings.
fn fit_pose(
    frame: &VisualLocalizationFrame,
    tilt: UnitQuaternion<f64>,
    parameters: &VisualParameters,
) -> Option<Isometry3<Robot, Field, f64>> {
    let camera_to_robot = frame.robot_to_camera.inner.cast::<f64>().inverse();
    let camera_rotation = tilt * camera_to_robot.rotation;
    let offset = tilt * camera_to_robot.translation.vector;
    let focals = frame.camera_intrinsic.focals.cast::<f64>();
    let center = frame
        .camera_intrinsic
        .optical_center
        .inner
        .coords
        .cast::<f64>();
    let camera = GravityCamera::new(
        camera_rotation.to_rotation_matrix().into_inner(),
        focals,
        center,
        parameters.min_reprojection_depth,
    )?;
    let observations = frame
        .associations
        .iter()
        .map(|a| {
            (
                a.field_point.inner.coords.xy().cast::<f64>(),
                a.detection.inner.coords.cast::<f64>(),
            )
        })
        .collect::<Vec<_>>();
    let rays = observations.iter().map(|&(field, pixel)| {
        let bearing = (pixel - center).component_div(&focals).push(1.0);
        (camera_rotation * bearing, field)
    });
    if rays
        .clone()
        .any(|(ray, _)| !ray.iter().all(|v| v.is_finite()) || ray.z >= -parameters.min_downward_ray)
    {
        return None;
    }
    let fit = fit_ground_similarity(rays.map(|(ray, field)| (-ray.xy() / ray.z, field)))?;
    let fit = camera.refine(fit, &observations, |pose| pose.height > offset.z)?;
    let yaw = UnitQuaternion::from_axis_angle(&Vector3::z_axis(), fit.yaw);
    let position = fit.position.push(fit.height) - yaw * offset;
    let pose = nalgebra::Isometry3::from_parts(Translation3::from(position), yaw * tilt);
    pose.to_homogeneous()
        .iter()
        .all(|v| v.is_finite())
        .then(|| Isometry3::wrap(pose))
}

/// Use a canonical field half for the first fit, then follow the candidate or trusted heading.
pub(super) fn seed_alignment(
    frame: &mut VisualLocalizationFrame,
    tilt: UnitQuaternion<f64>,
    heading: Option<HeadingConstraint>,
    candidate_heading: Option<Orientation2<Field, f64>>,
    parameters: &VisualParameters,
) -> Option<Isometry3<Robot, Field, f64>> {
    let mut pose = fit_pose(frame, tilt, parameters)?;
    let yaw = Orientation2::new(pose.inner.rotation.euler_angles().2);
    // Only the first startup exposure canonicalizes by position: x can jitter across halfway.
    let flip = match heading.map(|h| h.expected).or(candidate_heading) {
        Some(expected) => {
            expected.rotation_to(yaw).inner.angle().abs() > std::f64::consts::FRAC_PI_2
        }
        None => pose.inner.translation.x > 0.0,
    };
    if flip {
        pose.inner =
            nalgebra::Isometry3::rotation(Vector3::z() * std::f64::consts::PI) * pose.inner;
        for association in &mut frame.associations {
            association.field_point.inner.x = -association.field_point.inner.x;
            association.field_point.inner.y = -association.field_point.inner.y;
        }
    }
    if heading.is_some_and(|h| !h.accepts(Orientation2::new(pose.inner.rotation.euler_angles().2)))
    {
        return None;
    }
    reprojects(frame, pose, parameters).then_some(pose)
}
