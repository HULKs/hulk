use coordinate_systems::{Ground, LeftCameraPixel};
use linear_algebra::{Isometry3, Point2, Vector2, Vector3, vector};
use nalgebra::RealField;
use serde::{Deserialize, Serialize};

use crate::{Pinhole, PixelFrame};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(bound(serialize = "D: Serialize", deserialize = "D: Deserialize<'de>"))]
pub struct Horizon<To: PixelFrame = LeftCameraPixel, D: RealField + Copy = f32> {
    pub vanishing_point: Point2<To, D>,
    pub normal: Vector2<To, D>,
}

impl<To: PixelFrame, D: RealField + Copy> Horizon<To, D> {
    pub fn y_at_x(&self, x: D) -> D {
        -self.normal.x() * (x - self.vanishing_point.x()) / self.normal.y()
            + self.vanishing_point.y()
    }

    pub fn from_parameters(
        ground_to_camera: Isometry3<Ground, To::Camera, D>,
        intrinsics: &Pinhole<To, D>,
    ) -> Option<Self> {
        let up = ground_to_camera * Vector3::z_axis();
        // A vertical or absent horizon cannot be represented by y_at_x.
        if up.y().abs() <= D::default_epsilon() {
            return None;
        }

        // Project the optical axis onto the ground plane in camera coordinates.
        let forward = vector![
            -up.x() * up.z(),
            -up.y() * up.z(),
            up.x() * up.x() + up.y() * up.y()
        ];
        let vanishing_point = intrinsics.project(forward).ok()?;

        // Horizon bearings satisfy up · K⁻¹ [x, y, 1] = 0.
        let normal = Vector2::wrap(up.inner.xy().component_div(&intrinsics.focals));
        if normal.y() == D::zero() || !normal.inner.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(Self {
            vanishing_point,
            normal,
        })
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;
    use linear_algebra::point;
    use nalgebra::UnitQuaternion;

    use super::*;

    #[test]
    fn horizon_bearings_are_horizontal_with_pitch_roll_and_unequal_focals() {
        let intrinsics =
            Pinhole::<LeftCameraPixel>::new(nalgebra::vector![480.0, 620.0], point![315.0, 245.0]);
        let extrinsic = Isometry3::from(UnitQuaternion::from_euler_angles(1.2, 0.0, 0.3));
        let horizon = Horizon::from_parameters(extrinsic, &intrinsics).expect("visible horizon");

        for x in [0.0, 315.0, 640.0] {
            let bearing = intrinsics.bearing(point![x, horizon.y_at_x(x)]);
            assert_abs_diff_eq!((extrinsic.inverse() * bearing).z(), 0.0, epsilon = 1e-6);
        }
    }
}
