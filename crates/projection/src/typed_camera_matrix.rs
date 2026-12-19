use std::ops::Mul;

use coordinate_systems::Ground;
use linear_algebra::{Isometry3, Point2, Point3, Vector3};
use nalgebra::RealField;
use serde::{Deserialize, Serialize};

use crate::{Error, Horizon, IntrinsicModel, Pinhole, PixelFrame};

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
        self.intersect_plane(pixel, z)
    }

    fn intersect_plane(&self, pixel: Point2<To, D>, z: D) -> Result<Point3<From, D>, Error> {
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
        Ok(point.extend(z))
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
}
