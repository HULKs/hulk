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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::parameters;
    use coordinate_systems::{Camera, Pixel};
    use linear_algebra::{Point2, point};
    use projection::intrinsic::Intrinsic;
    use serde::Deserialize;

    #[test]
    fn sparse_tracking_updates_do_not_lower_the_global_initialization_requirement() {
        let mut frame = VisualLocalizationFrame {
            epoch: 0,
            generation: 0,
            source: VisualAssociationSource::Tracking,
            robot_to_camera: Isometry3::identity(),
            camera_intrinsic: Intrinsic::default(),
            associations: vec![FieldMarkAssociation {
                detection: point![10.0, 20.0],
                field_point: point![1.0, 0.0, 0.0],
            }],
        };
        let parameters = parameters().visual;
        let informative = |frame: &VisualLocalizationFrame| {
            informative_landmarks(&frame.associations, &parameters)
        };
        assert!(valid_visual_frame(&frame, &parameters));
        assert!(!informative(&frame));
        frame.associations.extend([
            FieldMarkAssociation {
                detection: point![30.0, 20.0],
                field_point: point![2.0, 0.0, 0.0],
            },
            FieldMarkAssociation {
                detection: point![50.0, 20.0],
                field_point: point![3.0, 0.0, 0.0],
            },
        ]);
        assert!(!informative(&frame));
        frame.associations[2].field_point = point![3.0, 1.0, 0.0];
        assert!(informative(&frame));
        frame.associations.truncate(1);
        frame.source = VisualAssociationSource::Global;
        assert!(!valid_visual_frame(&frame, &parameters));
        frame.source = VisualAssociationSource::Tracking;
        frame.associations.clear();
        assert!(!valid_visual_frame(&frame, &parameters));
    }

    #[test]
    fn recorded_ground_fit_is_refined_before_recovery_pixel_validation() {
        #[derive(Deserialize)]
        struct Detection {
            pixel: Point2<Pixel>,
            field: [f32; 2],
        }

        #[derive(Deserialize)]
        struct RecordedFrame {
            robot_to_camera: Isometry3<Robot, Camera>,
            intrinsics: Intrinsic,
            roll: f64,
            pitch: f64,
            detections: Vec<Detection>,
        }

        let recorded: RecordedFrame = serde_json::from_str(include_str!(
            "../../field_mark_association/src/global_association/recorded_frame.json"
        ))
        .unwrap();
        let parameters = parameters().visual;
        let tilt = UnitQuaternion::from_euler_angles(recorded.roll, recorded.pitch, 0.0);
        let mut frame = VisualLocalizationFrame {
            epoch: 0,
            generation: 0,
            source: VisualAssociationSource::Global,
            robot_to_camera: recorded.robot_to_camera,
            camera_intrinsic: recorded.intrinsics,
            associations: recorded
                .detections
                .into_iter()
                .map(|d| FieldMarkAssociation {
                    detection: d.pixel,
                    field_point: point![d.field[0], d.field[1], 0.0],
                })
                .collect(),
        };
        let pose = seed_alignment(&mut frame, tilt, None, None, &parameters).unwrap();
        let rms = reprojection_rms(&frame, pose, &parameters).unwrap();
        assert!((rms - 4.146).abs() < 0.01, "pixel RMS {rms}");
        assert!((pose.translation().z() - 0.448).abs() < 0.01);

        let yaw = pose.inner.rotation.euler_angles().2;
        let incompatible = HeadingConstraint {
            expected: Orientation2::new(yaw + std::f64::consts::FRAC_PI_2),
            max_error: 0.2,
        };
        assert!(
            seed_alignment(
                &mut frame,
                tilt,
                Some(incompatible),
                Some(Orientation2::new(yaw)),
                &parameters,
            )
            .is_none()
        );
    }

    #[test]
    fn visual_gates_change_admission_and_pixel_validation() {
        let mut parameters = parameters().visual;
        let mut frame = VisualLocalizationFrame {
            epoch: 0,
            generation: 0,
            source: VisualAssociationSource::Global,
            robot_to_camera: Isometry3::identity(),
            camera_intrinsic: Intrinsic::default(),
            associations: vec![
                FieldMarkAssociation {
                    field_point: point![0.0, 0.0, 2.0],
                    detection: point![0.0, 0.0],
                },
                FieldMarkAssociation {
                    field_point: point![4.0, 0.0, 2.0],
                    detection: point![2.0, 0.0],
                },
                FieldMarkAssociation {
                    field_point: point![0.0, 4.0, 2.0],
                    detection: point![0.0, 2.0],
                },
            ],
        };
        assert!(valid_visual_frame(&frame, &parameters));
        parameters.min_associations = 4;
        assert!(!valid_visual_frame(&frame, &parameters));
        parameters.min_associations = 3;
        parameters.min_detection_separation_px = 2.1;
        assert!(!valid_visual_frame(&frame, &parameters));
        parameters.min_detection_separation_px = 1.0;
        parameters.min_landmark_separation_m = 4.1;
        assert!(!valid_visual_frame(&frame, &parameters));
        frame.camera_intrinsic.optical_center = point![1.0, 0.0];
        let pose = Isometry3::identity();
        assert!(reprojects(&frame, pose, &parameters));
        parameters.max_rms_px = 0.5;
        assert!(!reprojects(&frame, pose, &parameters));
        parameters.min_reprojection_depth = 2.1;
        assert!(reprojection_rms(&frame, pose, &parameters).is_none());
    }
}
