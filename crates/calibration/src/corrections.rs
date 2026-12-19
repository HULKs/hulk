use nalgebra::{Rotation3, SVector, UnitQuaternion, vector};
use serde::{Deserialize, Serialize};

use approx_derive::{AbsDiffEq, RelativeEq};
use coordinate_systems::{Ground, LeftCamera, LeftCameraPixel};
use linear_algebra::IntoTransform;
use projection::CameraMatrix;

pub const AMOUNT_OF_PARAMETERS: usize = 3;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, AbsDiffEq, RelativeEq)]
#[abs_diff_eq(epsilon_type = f32)]
pub struct Corrections {
    pub correction_in_camera: Rotation3<f32>,
}

impl From<&SVector<f32, AMOUNT_OF_PARAMETERS>> for Corrections {
    fn from(parameters: &SVector<f32, AMOUNT_OF_PARAMETERS>) -> Self {
        Self {
            correction_in_camera: Rotation3::from_euler_angles(
                parameters[0],
                parameters[1],
                parameters[2],
            ),
        }
    }
}

impl From<&Corrections> for SVector<f32, AMOUNT_OF_PARAMETERS> {
    fn from(parameters: &Corrections) -> Self {
        let (roll, pitch, yaw) = parameters.correction_in_camera.euler_angles();
        vector![roll, pitch, yaw]
    }
}

pub(crate) fn get_corrected_camera_matrix(
    input_matrix: &CameraMatrix<Ground, LeftCameraPixel>,
    parameters: &Corrections,
) -> CameraMatrix<Ground, LeftCameraPixel> {
    let correction: linear_algebra::Rotation3<LeftCamera, LeftCamera> =
        UnitQuaternion::from_rotation_matrix(&parameters.correction_in_camera).framed_transform();
    CameraMatrix::new(correction * input_matrix.extrinsic, input_matrix.intrinsic)
}
