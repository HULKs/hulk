use std::ops::Mul;

use coordinate_systems::Ground;
use linear_algebra::{Isometry3, Point2, Point3, Vector3, vector};
use nalgebra::{Matrix2, Matrix2x3, RealField};
use serde::{Deserialize, Serialize};

use crate::{Error, Horizon, IntrinsicModel, Pinhole, PixelFrame};

struct PlaneIntersection<Frame, D: RealField + Copy> {
    point: Point3<Frame, D>,
    direction: Vector3<Frame, D>,
    scale: D,
}

/// Projects points in `From` into the image frame `To`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, ros_z::Message)]
#[serde(bound(
    serialize = "D: Serialize, Intrinsic: Serialize",
    deserialize = "D: Deserialize<'de>, Intrinsic: Deserialize<'de>"
))]
pub struct CameraMatrix<
    From,
    To: PixelFrame,
    D: RealField + Copy = f32,
    Intrinsic: IntrinsicModel<To, D> = Pinhole<To, D>,
> {
    pub intrinsic: Intrinsic,
    pub extrinsic: Isometry3<From, To::Camera, D>,
}

impl<From, To: PixelFrame, D: RealField + Copy, Model: IntrinsicModel<To, D>>
    CameraMatrix<From, To, D, Model>
{
    pub fn new(extrinsic: Isometry3<From, To::Camera, D>, intrinsic: Model) -> Self {
        Self {
            intrinsic,
            extrinsic,
        }
    }

    pub fn project(&self, point: Point3<From, D>) -> Result<Point2<To, D>, Error> {
        self.intrinsic.project((self.extrinsic * point).coords())
    }

    /// Camera-frame direction. Assumes valid calibration and finite pixel coordinates.
    pub fn bearing(&self, pixel: Point2<To, D>) -> Vector3<To::Camera, D> {
        self.intrinsic.bearing(pixel)
    }

    /// Camera origin and viewing direction in `From`. The direction need not be unit length.
    /// Assumes valid calibration and finite pixel coordinates.
    pub fn ray(&self, pixel: Point2<To, D>) -> (Point3<From, D>, Vector3<From, D>) {
        let camera_to_source = self.extrinsic.inverse();
        (
            camera_to_source.translation(),
            camera_to_source * self.bearing(pixel),
        )
    }

    /// Intersects the forward ray with the plane at height `z` in `From`.
    pub fn back_project_to_z(&self, pixel: Point2<To, D>, z: D) -> Result<Point3<From, D>, Error> {
        Ok(self.intersect_plane(pixel, z)?.point)
    }

    fn intersect_plane(
        &self,
        pixel: Point2<To, D>,
        z: D,
    ) -> Result<PlaneIntersection<From, D>, Error> {
        if !self.intrinsic.is_valid() {
            return Err(Error::InvalidProjection);
        }
        let (origin, direction) = self.ray(pixel);
        let scale = (z - origin.z()) / direction.z();
        if !scale.is_finite() || scale <= D::zero() {
            return Err(Error::NotOnProjectionPlane);
        }
        let point = origin.xy() + direction.xy() * scale;
        if !point.x().is_finite() || !point.y().is_finite() {
            return Err(Error::NotOnProjectionPlane);
        }
        Ok(PlaneIntersection {
            point: point.extend(z),
            direction,
            scale,
        })
    }
}

impl<From, To: PixelFrame, D: RealField + Copy, Model: IntrinsicModel<To, D> + PartialEq>
    CameraMatrix<From, To, D, Model>
{
    /// Interpolate between poses with the same calibration, without extrapolating.
    pub fn interpolate_pose(self, other: Self, fraction: D) -> Option<Self> {
        if !(D::zero()..=D::one()).contains(&fraction)
            || self.intrinsic != other.intrinsic
            || !self.intrinsic.is_valid()
        {
            return None;
        }
        for pose in [&self.extrinsic, &other.extrinsic] {
            if !pose.inner.to_homogeneous().iter().all(|v| v.is_finite()) {
                return None;
            }
        }
        if fraction == D::zero() {
            return Some(self);
        }
        if fraction == D::one() {
            return Some(other);
        }

        // Interpolate camera-to-source poses so translation follows the optical center.
        let before = self.extrinsic.inner.inverse();
        let after = other.extrinsic.inner.inverse();
        let mut pose = before.lerp_slerp(&after, fraction);
        pose.rotation.renormalize();
        Some(Self::new(Isometry3::wrap(pose.inverse()), self.intrinsic))
    }
}

impl<From, Via, To: PixelFrame, D: RealField + Copy, Model: IntrinsicModel<To, D>>
    Mul<Isometry3<From, Via, D>> for CameraMatrix<Via, To, D, Model>
{
    type Output = CameraMatrix<From, To, D, Model>;

    fn mul(self, rhs: Isometry3<From, Via, D>) -> Self::Output {
        CameraMatrix::new(self.extrinsic * rhs, self.intrinsic)
    }
}

impl<To: PixelFrame, D: RealField + Copy, Model: IntrinsicModel<To, D>>
    CameraMatrix<Ground, To, D, Model>
{
    pub fn ground_to_pixel(&self, point: Point2<Ground, D>) -> Result<Point2<To, D>, Error> {
        self.project(point.extend(D::zero()))
    }

    pub fn pixel_to_ground(&self, pixel: Point2<To, D>) -> Result<Point2<Ground, D>, Error> {
        Ok(self.back_project_to_z(pixel, D::zero())?.xy())
    }
}

impl<To: PixelFrame, D: RealField + Copy> CameraMatrix<Ground, To, D> {
    pub fn horizon(&self) -> Option<Horizon<To, D>> {
        Horizon::from_parameters(self.extrinsic, &self.intrinsic)
    }
}

impl<From, To: PixelFrame, D: RealField + Copy> CameraMatrix<From, To, D> {
    /// Projects the sphere center and estimates its pixel radius using the vertical field of view.
    pub fn project_sphere(
        &self,
        center: Point3<From, D>,
        radius: D,
        image_height: D,
    ) -> Result<(Point2<To, D>, D), Error> {
        if !radius.is_finite()
            || radius <= D::zero()
            || !image_height.is_finite()
            || image_height <= D::zero()
        {
            return Err(Error::InvalidProjection);
        }
        let ray = (self.extrinsic * center).coords();
        let pixel = self.intrinsic.project(ray)?;
        let distance = ray.norm();
        if !distance.is_finite() || distance <= D::zero() {
            return Err(Error::InvalidProjection);
        }
        let vertical_fov = Pinhole::<To, D>::field_of_view(image_height, self.intrinsic.focals.y);
        let pixel_radius = image_height * radius.atan2(distance) / vertical_fov;
        if !pixel_radius.is_finite() || pixel_radius <= D::zero() {
            return Err(Error::InvalidProjection);
        }
        Ok((pixel, pixel_radius))
    }

    /// Projects a point and differentiates pixel (u, v) with respect to (X, Y, Z) in `From`.
    pub fn project_with_jacobian(
        &self,
        point: Point3<From, D>,
    ) -> Result<(Point2<To, D>, Matrix2x3<D>), Error> {
        let ray = (self.extrinsic * point).coords();
        let (pixel, camera_jacobian) = self.intrinsic.project_with_jacobian(ray)?;
        let jacobian =
            camera_jacobian * self.extrinsic.inner.rotation.to_rotation_matrix().matrix();
        if !jacobian.iter().all(|v| v.is_finite()) {
            return Err(Error::InvalidProjection);
        }
        Ok((pixel, jacobian))
    }

    pub fn projection_jacobian(&self, point: Point3<From, D>) -> Result<Matrix2x3<D>, Error> {
        Ok(self.project_with_jacobian(point)?.1)
    }

    /// Derivatives of the unnormalized ray direction in `From` with respect to u and v.
    pub(crate) fn bearing_derivatives(&self) -> [Vector3<From, D>; 2] {
        let rotation = self.extrinsic.rotation().inverse();
        let focals = self.intrinsic.focals;
        [
            rotation * vector![D::one() / focals.x, D::zero(), D::zero()],
            rotation * vector![D::zero(), D::one() / focals.y, D::zero()],
        ]
    }

    /// Intersects the ray and differentiates (X, Y) in `From` with respect to (u, v) at fixed `z`.
    pub fn back_project_to_z_with_jacobian(
        &self,
        pixel: Point2<To, D>,
        z: D,
    ) -> Result<(Point3<From, D>, Matrix2<D>), Error> {
        let PlaneIntersection {
            point,
            direction,
            scale,
        } = self.intersect_plane(pixel, z)?;
        // At fixed height, the scale varies inversely with the ray's z component.
        let columns = self.bearing_derivatives().map(|derivative| {
            (derivative.xy() - direction.xy() * (derivative.z() / direction.z())).inner * scale
        });
        let jacobian = Matrix2::from_columns(&columns);
        if !jacobian.iter().all(|v| v.is_finite()) {
            return Err(Error::InvalidProjection);
        }
        Ok((point, jacobian))
    }

    pub fn back_projection_jacobian(
        &self,
        pixel: Point2<To, D>,
        z: D,
    ) -> Result<Matrix2<D>, Error> {
        Ok(self.back_project_to_z_with_jacobian(pixel, z)?.1)
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_relative_eq;
    use coordinate_systems::{LeftCameraPixel, Robot};
    use linear_algebra::{Orientation3, point};
    use nalgebra::matrix;

    use super::*;

    #[test]
    fn head_sweep_interpolates_within_compatible_brackets() {
        let sample = |angle| {
            CameraMatrix::<Robot, LeftCameraPixel>::new(
                Isometry3::from_parts(
                    vector![0.05, 0.0, 0.25],
                    Orientation3::from_euler_angles(0.0, angle, 0.0),
                )
                .inverse(),
                Pinhole::default(),
            )
        };
        let before = sample(0.0);
        let after = sample(0.2);
        let middle = before.interpolate_pose(after, 0.5).unwrap();
        assert_relative_eq!(
            middle.extrinsic.inner.to_homogeneous(),
            sample(0.1).extrinsic.inner.to_homogeneous(),
            epsilon = 1e-6
        );
        assert_eq!(before.interpolate_pose(before, 0.0), Some(before));
        assert!(before.interpolate_pose(after, 1.1).is_none());
        let mut changed = after;
        changed.intrinsic.focals.x += 1.0;
        assert!(before.interpolate_pose(changed, 0.5).is_none());
    }

    #[test]
    fn back_projection_jacobian_matches_inverse_homography() -> Result<(), Error> {
        let camera = CameraMatrix::<Ground, LeftCameraPixel, f64>::new(
            Isometry3::from_parts(
                vector![0.2, -0.3, 1.5],
                Orientation3::from_euler_angles(0.1, -0.4, 0.2),
            ),
            Pinhole::new(nalgebra::vector![530.0, 480.0], point![320.0, 240.0]),
        );
        let point = point![1.2, -0.4, 0.105];
        let pixel = camera.project(point)?;
        let actual = camera.back_projection_jacobian(pixel, point.z())?;
        let plane = camera.inverse(point.z())?;
        assert_relative_eq!(
            plane.back_project(pixel)?.inner,
            point.inner,
            epsilon = 1e-12
        );
        let inverse = plane.as_matrix();
        let depth = (camera.extrinsic * point).z();
        let homogeneous = inverse * pixel.inner.to_homogeneous();
        assert_relative_eq!(homogeneous.z, depth.recip(), epsilon = 1e-12);
        let x = point.x();
        let y = point.y();
        let expected = matrix![
            inverse.m11 - inverse.m31 * x, inverse.m12 - inverse.m32 * x;
            inverse.m21 - inverse.m31 * y, inverse.m22 - inverse.m32 * y;
        ] * depth;

        assert_relative_eq!(actual, expected, max_relative = 1e-12);
        Ok(())
    }
}
