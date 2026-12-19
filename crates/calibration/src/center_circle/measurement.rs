use serde::{Deserialize, Serialize};

use coordinate_systems::{Ground, LeftCameraPixel};
use projection::CameraMatrix;

use super::circle_points::CenterCirclePoints;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Measurement {
    pub matrix: CameraMatrix<Ground, LeftCameraPixel>,
    pub circle_and_points: CenterCirclePoints<LeftCameraPixel>,
}
