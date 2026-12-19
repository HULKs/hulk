use coordinate_systems::LeftCameraPixel;
use linear_algebra::{Point2, Vector2, Vector3, point, vector};
use nalgebra::{Matrix2x3, RealField};
use ros2::sensor_msgs::camera_info::CameraInfo;
use serde::{Deserialize, Serialize};

use crate::{Error, PixelFrame};

pub trait IntrinsicModel<To: PixelFrame, D: RealField + Copy> {
    fn is_valid(&self) -> bool;
    fn project(&self, ray: Vector3<To::Camera, D>) -> Result<Point2<To, D>, Error>;
    fn bearing(&self, pixel: Point2<To, D>) -> Vector3<To::Camera, D>;
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, ros_z::Message)]
#[serde(bound(serialize = "D: Serialize", deserialize = "D: Deserialize<'de>"))]
pub struct Pinhole<To: PixelFrame = LeftCameraPixel, D: RealField + Copy = f32> {
    pub focals: nalgebra::Vector2<D>,
    pub optical_center: Point2<To, D>,
}

impl<To: PixelFrame, D: RealField + Copy> Default for Pinhole<To, D> {
    fn default() -> Self {
        Self {
            focals: nalgebra::Vector2::repeat(D::one()),
            optical_center: point![D::zero(), D::zero()],
        }
    }
}

impl<To: PixelFrame, D: RealField + Copy> Pinhole<To, D> {
    /// Whether finite pinhole projection parameters have positive focal lengths.
    pub fn is_valid(&self) -> bool {
        self.focals.iter().all(|f| f.is_finite() && *f > D::zero())
            && self.optical_center.inner.iter().all(|v| v.is_finite())
    }

    pub fn new(focal_length: nalgebra::Vector2<D>, optical_center: Point2<To, D>) -> Self {
        Self {
            focals: focal_length,
            optical_center,
        }
    }

    pub fn from_normalized(
        focal_length: nalgebra::Vector2<D>,
        optical_center: nalgebra::Point2<D>,
        image_size: Vector2<To, D>,
    ) -> Self {
        Self::new(
            focal_length.component_mul(&image_size.inner),
            Vector2::wrap(optical_center.coords.component_mul(&image_size.inner)).as_point(),
        )
    }

    pub fn as_matrix(&self) -> nalgebra::Matrix3x4<D> {
        let zero = D::zero();
        nalgebra::matrix![
            self.focals.x, zero, self.optical_center.x(), zero;
            zero, self.focals.y, self.optical_center.y(), zero;
            zero, zero, D::one(), zero;
        ]
    }

    pub fn project(&self, ray: Vector3<To::Camera, D>) -> Result<Point2<To, D>, Error> {
        Ok(self.project_with_inverse_depth(ray)?.0)
    }

    /// Projects a camera-frame ray and differentiates (u, v) with respect to (X, Y, Z).
    pub fn project_with_jacobian(
        &self,
        ray: Vector3<To::Camera, D>,
    ) -> Result<(Point2<To, D>, Matrix2x3<D>), Error> {
        let (pixel, inverse_depth) = self.project_with_inverse_depth(ray)?;
        let fx = self.focals.x * inverse_depth;
        let fy = self.focals.y * inverse_depth;
        let jacobian = nalgebra::matrix![
            fx, D::zero(), -fx * (ray.x() * inverse_depth);
            D::zero(), fy, -fy * (ray.y() * inverse_depth);
        ];
        if !jacobian.iter().all(|v| v.is_finite()) {
            return Err(Error::InvalidProjection);
        }
        Ok((pixel, jacobian))
    }

    fn project_with_inverse_depth(
        &self,
        ray: Vector3<To::Camera, D>,
    ) -> Result<(Point2<To, D>, D), Error> {
        if !self.is_valid() || !ray.inner.iter().all(|v| v.is_finite()) {
            return Err(Error::InvalidProjection);
        }
        if ray.z() <= D::zero() {
            return Err(Error::BehindCamera);
        }

        let inverse_depth = D::one() / ray.z();
        let pixel = point![
            self.focals.x * (ray.x() * inverse_depth) + self.optical_center.x(),
            self.focals.y * (ray.y() * inverse_depth) + self.optical_center.y()
        ];
        if !pixel.inner.iter().all(|v| v.is_finite()) {
            return Err(Error::InvalidProjection);
        }
        Ok((pixel, inverse_depth))
    }

    /// Unnormalized direction at unit depth. Assumes valid intrinsics and finite pixels.
    pub fn bearing(&self, pixel: Point2<To, D>) -> Vector3<To::Camera, D> {
        let x = (pixel.x() - self.optical_center.x()) / self.focals.x;
        let y = (pixel.y() - self.optical_center.y()) / self.focals.y;

        vector![x, y, D::one()]
    }

    pub fn calculate_field_of_view(
        focal_lengths: nalgebra::Vector2<D>,
        image_size: Vector2<To, D>,
    ) -> nalgebra::Vector2<D> {
        // Ref:  https://www.edmundoptics.eu/knowledge-center/application-notes/imaging/understanding-focal-length-and-field-of-view/
        image_size
            .inner
            .zip_map(&focal_lengths, Self::field_of_view)
    }

    pub(crate) fn field_of_view(image_dimension: D, focal_length: D) -> D {
        let two = D::one() + D::one();
        two * (image_dimension / two / focal_length).atan()
    }
}

impl<To: PixelFrame, D: RealField + Copy> IntrinsicModel<To, D> for Pinhole<To, D> {
    fn is_valid(&self) -> bool {
        self.is_valid()
    }

    fn project(&self, ray: Vector3<To::Camera, D>) -> Result<Point2<To, D>, Error> {
        self.project(ray)
    }

    fn bearing(&self, pixel: Point2<To, D>) -> Vector3<To::Camera, D> {
        self.bearing(pixel)
    }
}

impl<To: PixelFrame> TryFrom<&CameraInfo> for Pinhole<To> {
    type Error = Error;

    fn try_from(camera_info: &CameraInfo) -> Result<Self, Error> {
        let p = &camera_info.p;
        if p[1] != 0.0 || p[4] != 0.0 || p[8..] != [0.0, 0.0, 1.0, 0.0] {
            return Err(Error::InvalidProjection);
        }

        // The translation column of the rectified projection belongs to the extrinsics.
        let pinhole = Self::new(
            nalgebra::vector![p[0] as f32, p[5] as f32],
            point![p[2] as f32, p[6] as f32],
        );
        pinhole
            .is_valid()
            .then_some(pinhole)
            .ok_or(Error::InvalidProjection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intrinsic_validity_checks_focals_and_center() {
        assert!(Pinhole::<LeftCameraPixel>::default().is_valid());
        for value in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(
                !Pinhole::<LeftCameraPixel>::new(nalgebra::vector![value, 1.0], point![0.0, 0.0])
                    .is_valid()
            );
            assert!(
                !Pinhole::<LeftCameraPixel>::new(nalgebra::vector![1.0, value], point![0.0, 0.0])
                    .is_valid()
            );
        }
        for value in [f32::NAN, f32::INFINITY] {
            assert!(
                !Pinhole::<LeftCameraPixel>::new(nalgebra::vector![1.0, 1.0], point![value, 0.0])
                    .is_valid()
            );
            assert!(
                !Pinhole::<LeftCameraPixel>::new(nalgebra::vector![1.0, 1.0], point![0.0, value])
                    .is_valid()
            );
        }
    }

    #[test]
    fn intrinsic_projection() -> Result<(), Error> {
        let intrinsic =
            Pinhole::<LeftCameraPixel>::new(nalgebra::vector![2.0, 2.0], point![1.0, 1.0]);
        let point = vector![0.0, 0.0, 1.0];
        let projected = intrinsic.project(point)?;
        assert_eq!(projected, point![1.0, 1.0]);
        Ok(())
    }

    #[test]
    fn checked_projection_rejects_invalid_calibration_rays_and_overflow() {
        let mut intrinsic = Pinhole::<LeftCameraPixel>::default();
        for ray in [
            vector![f32::NAN, 0.0, 1.0],
            vector![0.0, 0.0, f32::INFINITY],
            vector![f32::MAX, 0.0, 0.5],
        ] {
            assert!(matches!(
                intrinsic.project(ray),
                Err(Error::InvalidProjection)
            ));
        }
        intrinsic.focals.x = 0.0;
        assert!(matches!(
            intrinsic.project(Vector3::z_axis()),
            Err(Error::InvalidProjection)
        ));
    }

    #[test]
    fn intrinsic_bearing() {
        let intrinsic =
            Pinhole::<LeftCameraPixel>::new(nalgebra::vector![2.0, 2.0], point![1.0, 1.0]);
        let pixel = point![1.0, 1.0];
        let bearing = intrinsic.bearing(pixel);
        assert_eq!(bearing, vector![0.0, 0.0, 1.0]);
    }
}
