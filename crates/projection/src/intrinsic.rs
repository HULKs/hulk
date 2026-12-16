use coordinate_systems::{Camera, NormalizedDeviceCoordinates, Pixel};
use linear_algebra::{Point2, Vector2, Vector3, point, vector};
use ros2::sensor_msgs::camera_info::CameraInfo;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, ros_z::Message)]
pub struct Intrinsic {
    pub focals: nalgebra::Vector2<f32>,
    pub optical_center: Point2<Pixel>,
}

impl Default for Intrinsic {
    fn default() -> Self {
        Self {
            focals: nalgebra::vector![1.0, 1.0],
            optical_center: point![0.0, 0.0],
        }
    }
}

impl Intrinsic {
    /// Check that all pinhole parameters are finite and both focal lengths are positive.
    pub fn is_valid(&self) -> bool {
        self.focals.iter().all(|f| f.is_finite() && *f > 0.0)
            && self.optical_center.inner.iter().all(|v| v.is_finite())
    }

    pub fn new(focal_length: nalgebra::Vector2<f32>, optical_center: Point2<Pixel>) -> Self {
        Self {
            focals: focal_length,
            optical_center,
        }
    }

    pub fn as_matrix(&self) -> nalgebra::Matrix3x4<f32> {
        nalgebra::matrix![
            self.focals.x, 0.0, self.optical_center.x(), 0.0;
            0.0, self.focals.y, self.optical_center.y(), 0.0;
            0.0, 0.0, 1.0, 0.0;
        ]
    }

    pub fn transform(&self, ray: Vector3<Camera>) -> Vector3<NormalizedDeviceCoordinates> {
        let (x, y, z) = (ray.x(), ray.y(), ray.z());

        vector![
            self.focals.x * x + self.optical_center.x() * z,
            self.focals.y * y + self.optical_center.y() * z,
            z
        ]
    }

    pub fn project(&self, ray: Vector3<Camera>) -> Point2<Pixel> {
        let projected = self.transform(ray);
        point![projected.x() / projected.z(), projected.y() / projected.z()]
    }

    pub fn bearing(&self, pixel: Point2<Pixel>) -> Vector3<Camera> {
        let x = (pixel.x() - self.optical_center.x()) / self.focals.x;
        let y = (pixel.y() - self.optical_center.y()) / self.focals.y;

        vector![x, y, 1.0]
    }

    pub fn calculate_field_of_view(
        focal_lengths: nalgebra::Vector2<f32>,
        image_size: Vector2<Pixel>,
    ) -> nalgebra::Vector2<f32> {
        // Ref:  https://www.edmundoptics.eu/knowledge-center/application-notes/imaging/understanding-focal-length-and-field-of-view/
        image_size
            .inner
            .zip_map(&focal_lengths, |image_dim, focal_length| -> f32 {
                2.0 * (image_dim * 0.5 / focal_length).atan()
            })
    }
}

impl From<&CameraInfo> for Intrinsic {
    fn from(camera_info: &CameraInfo) -> Self {
        Intrinsic {
            focals: nalgebra::vector![camera_info.p[0] as f32, camera_info.p[5] as f32],
            optical_center: point!(camera_info.p[2] as f32, camera_info.p[6] as f32),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intrinsic_validity_checks_focals_and_center() {
        assert!(Intrinsic::default().is_valid());
        for value in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(!Intrinsic::new(nalgebra::vector![value, 1.0], point![0.0, 0.0]).is_valid());
            assert!(!Intrinsic::new(nalgebra::vector![1.0, value], point![0.0, 0.0]).is_valid());
        }
        for value in [f32::NAN, f32::INFINITY] {
            assert!(!Intrinsic::new(nalgebra::vector![1.0, 1.0], point![value, 0.0]).is_valid());
            assert!(!Intrinsic::new(nalgebra::vector![1.0, 1.0], point![0.0, value]).is_valid());
        }
    }

    #[test]
    fn intrinsic_projection() {
        let intrinsic = Intrinsic::new(nalgebra::vector![2.0, 2.0], point![1.0, 1.0]);
        let point = vector![0.0, 0.0, 1.0];
        let projected = intrinsic.project(point);
        assert_eq!(projected, point![1.0, 1.0]);
    }

    #[test]
    fn intrinsic_bearing() {
        let intrinsic = Intrinsic::new(nalgebra::vector![2.0, 2.0], point![1.0, 1.0]);
        let pixel = point![1.0, 1.0];
        let bearing = intrinsic.bearing(pixel);
        assert_eq!(bearing, vector![0.0, 0.0, 1.0]);
    }
}
