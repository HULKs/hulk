use serde::{Deserialize, Serialize};

use coordinate_systems::{Ground, LeftCameraPixel};
use projection::CameraMatrix;

use super::lines::Lines;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Measurement {
    pub matrix: CameraMatrix<Ground, LeftCameraPixel>,
    pub lines: Lines<LeftCameraPixel>,
}
