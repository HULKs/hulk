//! Analytic look-at geometry for K1. Target selection and motor control live elsewhere.

use std::f32::consts::TAU;

use coordinate_systems::{Ground, Head, LeftCameraPixel, Robot};
use kinematics::{forward::head_to_robot, joints::head::HeadJoints};
use linear_algebra::{Isometry3, Point2, Point3, Vector2, Vector3, point};
use projection::CameraMatrix;
use types::{motion_command::ImageRegion, parameters::ImageRegionParameters};

// Numerical tolerances for solving and checking look-at geometry.
const MINIMUM_DISTANCE: f32 = 1e-6;
const MAXIMUM_PIXEL_ERROR: f32 = 0.05;

pub(crate) struct LookAtTarget {
    pub(crate) position: Point3<Ground>,
    pub(crate) image_region: ImageRegion,
}

pub(crate) struct LookAtGeometry<'a> {
    pub(crate) head_to_left_camera_pixel: &'a CameraMatrix<Head, LeftCameraPixel>,
    pub(crate) image_size: Vector2<LeftCameraPixel>,
    pub(crate) ground_to_robot: Isometry3<Ground, Robot>,
}

impl LookAtGeometry<'_> {
    fn validate(&self) -> Result<(), LookAtError> {
        let camera = self.head_to_left_camera_pixel;
        let valid = self
            .image_size
            .inner
            .iter()
            .all(|value| value.is_finite() && *value > 0.0)
            && camera.intrinsic.is_valid()
            && valid_transform(self.ground_to_robot)
            && valid_transform(camera.extrinsic);
        if !valid {
            return Err(LookAtError::InvalidGeometry);
        }
        Ok(())
    }
}

struct RayGeometry {
    /// Vector from the pitch pivot to the target, expressed in Robot.
    pivot_target: Vector3<Robot>,
    camera_origin: Point3<Head>,
    /// Unit direction of the requested image ray, expressed in Head.
    camera_ray: Vector3<Head>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LookAtError {
    InvalidTarget,
    InvalidGeometry,
    InvalidReferencePosition,
    NoSolution,
}

/// Place a ground-relative point at the requested image position.
/// The reference position chooses the nearest solution, including equivalent full turns;
/// use the last commanded position, or the measured position before initialization.
/// Returned angles are unconstrained: joint control owns mechanical limits.
pub(crate) fn look_at(
    target: &LookAtTarget,
    geometry: &LookAtGeometry<'_>,
    parameters: &ImageRegionParameters,
    reference_position: HeadJoints<f32>,
) -> Result<HeadJoints<f32>, LookAtError> {
    let position = target.position;
    if !position.inner.coords.iter().all(|value| value.is_finite()) {
        return Err(LookAtError::InvalidTarget);
    }
    if !reference_position.into_iter().all(f32::is_finite) {
        return Err(LookAtError::InvalidReferencePosition);
    }
    geometry.validate()?;
    let pixel = requested_pixel(target.image_region, parameters, geometry.image_size);
    let RayGeometry {
        pivot_target,
        camera_origin,
        camera_ray,
    } = ray_geometry(position, pixel, geometry);
    let mut best = None;
    let mut best_distance = f32::INFINITY;

    for distance in
        ray_distances(pivot_target, camera_origin, camera_ray).ok_or(LookAtError::NoSolution)?
    {
        if distance <= MINIMUM_DISTANCE || !distance.is_finite() {
            continue;
        }
        let point_on_ray = camera_origin + camera_ray * distance;
        let Some(candidates) = joint_solutions(pivot_target, point_on_ray, reference_position)
        else {
            continue;
        };
        for candidate in candidates {
            if !frames_target(candidate, position, pixel, geometry) {
                continue;
            }
            let distance = (candidate.yaw - reference_position.yaw).powi(2)
                + (candidate.pitch - reference_position.pitch).powi(2);
            if distance < best_distance {
                best = Some(candidate);
                best_distance = distance;
            }
        }
    }
    best.ok_or(LookAtError::NoSolution)
}

fn requested_pixel(
    region: ImageRegion,
    parameters: &ImageRegionParameters,
    image_size: Vector2<LeftCameraPixel>,
) -> Point2<LeftCameraPixel> {
    let normalized = match region {
        ImageRegion::Center => parameters.center,
        ImageRegion::Bottom => parameters.bottom,
        ImageRegion::Top => parameters.top,
    };
    point![
        normalized.x() * image_size.x(),
        normalized.y() * image_size.y()
    ]
}

fn valid_transform<From, To>(transform: Isometry3<From, To>) -> bool {
    transform
        .inner
        .translation
        .vector
        .iter()
        .all(|value| value.is_finite())
        && (transform.inner.rotation.quaternion().norm_squared() - 1.0).abs() < 1e-5
}

fn ray_geometry(
    target: Point3<Ground>,
    pixel: Point2<LeftCameraPixel>,
    geometry: &LookAtGeometry<'_>,
) -> RayGeometry {
    let target_in_robot = geometry.ground_to_robot * target;
    // K1's pitch pivot lies on the yaw axis, so its position is independent of yaw.
    let pivot = head_to_robot(&HeadJoints::default()).translation();
    let pivot_target = target_in_robot - pivot;
    let (camera_origin, camera_ray) = geometry.head_to_left_camera_pixel.ray(pixel);
    RayGeometry {
        pivot_target,
        camera_origin,
        camera_ray: camera_ray.normalize(),
    }
}

/// Rotations preserve distance to the pivot. Intersect c + d*r with the sphere
/// of radius |target|: d² + 2(c·r)d + |c|² - |target|² = 0, with |r| = 1.
fn ray_distances(
    target: Vector3<Robot>,
    origin: Point3<Head>,
    ray: Vector3<Head>,
) -> Option<[f32; 2]> {
    let along = origin.coords().dot(&ray);
    let constant = origin.coords().norm_squared() - target.norm_squared();
    let discriminant = along * along - constant;
    if discriminant < 0.0 {
        return None;
    }
    // Stable quadratic roots avoid cancellation when a target is close to the camera.
    let root = -along - discriminant.sqrt().copysign(along);
    if root == 0.0 {
        Some([0.0; 2])
    } else {
        Some([root, constant / root])
    }
}

/// Solve target = Rz(yaw) * Ry(pitch) * point. Pitch preserves the Y coordinate;
/// yaw preserves height. Both possible signs of the intermediate X are considered.
fn joint_solutions(
    target: Vector3<Robot>,
    point: Point3<Head>,
    reference_position: HeadJoints<f32>,
) -> Option<[HeadJoints<f32>; 2]> {
    let horizontal_squared = target.x() * target.x() + target.y() * target.y();
    let x_squared = horizontal_squared - point.y() * point.y();
    let roundoff = 8.0 * f32::EPSILON * target.norm_squared().max(point.coords().norm_squared());
    if x_squared < -roundoff {
        return None;
    }
    Some(
        [x_squared.max(0.0).sqrt(), -x_squared.max(0.0).sqrt()].map(|x| {
            let yaw = if horizontal_squared <= MINIMUM_DISTANCE.powi(2) {
                reference_position.yaw
            } else {
                target.y().atan2(target.x()) - point.y().atan2(x)
            };
            let pitch = if point.x().hypot(point.z()) <= MINIMUM_DISTANCE {
                reference_position.pitch
            } else {
                point.z().atan2(point.x()) - target.z().atan2(x)
            };
            HeadJoints {
                yaw: nearest_equivalent(yaw, reference_position.yaw),
                pitch: nearest_equivalent(pitch, reference_position.pitch),
            }
        }),
    )
}

fn nearest_equivalent(angle: f32, reference_angle: f32) -> f32 {
    angle + TAU * ((reference_angle - angle) / TAU).round()
}

fn frames_target(
    candidate_position: HeadJoints<f32>,
    target: Point3<Ground>,
    pixel: Point2<LeftCameraPixel>,
    geometry: &LookAtGeometry<'_>,
) -> bool {
    let camera = geometry.head_to_left_camera_pixel;
    let ground_to_camera =
        camera.extrinsic * head_to_robot(&candidate_position).inverse() * geometry.ground_to_robot;
    let camera_target = ground_to_camera * target;
    if camera_target.z() <= MINIMUM_DISTANCE {
        return false;
    }
    camera
        .intrinsic
        .project(camera_target.coords())
        .is_ok_and(|projected| (projected - pixel).norm() <= MAXIMUM_PIXEL_ERROR)
}
