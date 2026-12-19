use linear_algebra::{Point2, Point3, Transform, point};
use nalgebra::{Matrix3, RealField, matrix};

use crate::{CameraMatrix, Error, PixelFrame};

/// Reusable pinhole inverse for a fixed plane at height `z` in `To`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InverseCameraProjection<From: PixelFrame, To, D: RealField + Copy = f32> {
    back_project: Transform<From, To, Matrix3<D>>,
    z: D,
}

impl<From, To: PixelFrame, D: RealField + Copy> CameraMatrix<From, To, D> {
    /// Inverts the plane-to-image homography, which is singular for a plane through the camera.
    pub fn inverse(&self, z: D) -> Result<InverseCameraProjection<To, From, D>, Error> {
        if !self.intrinsic.is_valid() || !z.is_finite() {
            return Err(Error::InvalidProjection);
        }
        let camera_to_source = self.extrinsic.inner.inverse();
        let origin = camera_to_source.translation.vector;
        let height = z - origin.z;
        if !height.is_finite() || height == D::zero() {
            return Err(Error::NotInvertible);
        }

        let focals = self.intrinsic.focals;
        let center = self.intrinsic.optical_center;
        let zero = D::zero();
        let one = D::one();
        let inverse_intrinsic = matrix![
            one / focals.x, zero, -center.x() / focals.x;
            zero, one / focals.y, -center.y() / focals.y;
            zero, zero, one;
        ];
        let mut inverse = camera_to_source.rotation.to_rotation_matrix() * inverse_intrinsic;
        // For ray d, preserve reciprocal depth w = d.z / height in the last row.
        for mut column in inverse.column_iter_mut() {
            let w = column.z / height;
            column.x += origin.x * w;
            column.y += origin.y * w;
            column.z = w;
        }
        if !inverse.iter().all(|value| value.is_finite()) {
            return Err(Error::NotInvertible);
        }

        Ok(InverseCameraProjection {
            back_project: Transform::wrap(inverse),
            z,
        })
    }
}

impl<From: PixelFrame, To, D: RealField + Copy> InverseCameraProjection<From, To, D> {
    /// Rejects intersections at infinity or behind the camera.
    pub fn back_project(&self, pixel: Point2<From, D>) -> Result<Point3<To, D>, Error> {
        let point = self.back_project.inner * pixel.inner.to_homogeneous();
        if !point.z.is_finite() || point.z <= D::zero() {
            return Err(Error::NotOnProjectionPlane);
        }
        let x = point.x / point.z;
        let y = point.y / point.z;
        if !x.is_finite() || !y.is_finite() {
            return Err(Error::NotOnProjectionPlane);
        }
        Ok(point![x, y, self.z])
    }

    pub fn as_matrix(&self) -> Matrix3<D> {
        self.back_project.inner
    }
}

#[cfg(test)]
mod tests {
    use coordinate_systems::{Ground, LeftCameraPixel};
    use linear_algebra::{Isometry3, vector};

    use super::*;
    use crate::Pinhole;

    #[test]
    fn inverse_projects_onto_a_fixed_plane() -> Result<(), Error> {
        let mut camera = CameraMatrix::<Ground, LeftCameraPixel>::new(
            Isometry3::from_translation(vector![0.0, 0.0, 1.0]),
            Pinhole::new(nalgebra::vector![1.0, 1.0], point![1.0, 1.0]),
        );
        let inverse = camera.inverse(0.0)?;
        assert_eq!(
            inverse.back_project(point![2.0, 3.0])?,
            point![1.0, 2.0, 0.0]
        );
        assert!(matches!(camera.inverse(-1.0), Err(Error::NotInvertible)));
        camera.intrinsic.focals.x = -1.0;
        assert!(matches!(camera.inverse(0.0), Err(Error::InvalidProjection)));
        Ok(())
    }
}
