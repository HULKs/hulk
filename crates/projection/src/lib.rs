//! Frame-checked camera projections. Compose transforms right to left, just as
//! for `Isometry3`: `head_to_pixel * robot_to_head` projects robot coordinates.
//!
//! ```
//! use coordinate_systems::{Head, LeftCameraPixel, Robot};
//! use linear_algebra::{Isometry3, point, vector};
//! use projection::{CameraMatrix, Pinhole};
//!
//! let head_to_pixel = CameraMatrix::<Head, LeftCameraPixel>::new(
//!     Isometry3::identity(),
//!     Pinhole::new(nalgebra::vector![400.0, 400.0], point![320.0, 240.0]),
//! );
//! let robot_to_head = Isometry3::<Robot, Head>::from_translation(vector![0.0, 0.0, -0.5]);
//! let robot_to_pixel = head_to_pixel * robot_to_head;
//! let pixel = robot_to_pixel.project(point![0.5, 0.0, 2.5])?;
//! assert_eq!(pixel, point![420.0, 240.0]);
//! assert_eq!(robot_to_pixel.back_project_to_z(pixel, 2.5)?, point![0.5, 0.0, 2.5]);
//! # Ok::<(), projection::Error>(())
//! ```
//!
//! The third parameter selects the scalar (`f32` by default). The fourth
//! stores the intrinsic model itself, defaulting to [`Pinhole`] with the same
//! pixel frame and scalar.
//!
//! Use [`Pinhole::project`] for directions already in the optical frame and
//! [`CameraMatrix::project`] for points in the source frame. Both check
//! calibration and positive depth. Neither clips pixels to image bounds.
//!
//! For first-order uncertainty propagation, the `*_with_jacobian` methods
//! return the value and its derivative with respect to the input coordinates.
//! Given input covariance `cov`, compute `j * cov * j.transpose()`. Calibration,
//! pose and any specified plane height are held fixed.

mod typed_camera_matrix;
mod typed_camera_projection;
mod typed_horizon;
mod typed_intrinsic;

use coordinate_systems::{LeftCamera, LeftCameraPixel};
use thiserror::Error;
pub use typed_camera_matrix::CameraMatrix;
pub use typed_camera_projection::InverseCameraProjection;
pub use typed_horizon::Horizon;
pub use typed_intrinsic::{IntrinsicModel, Pinhole};

/// Associates image coordinates with the optical frame they are measured in.
pub trait PixelFrame: Copy {
    type Camera: Copy + Send + Sync + 'static;
}

impl PixelFrame for LeftCameraPixel {
    type Camera = LeftCamera;
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid camera parameters or non-finite projection")]
    InvalidProjection,
    #[error("position is behind the camera")]
    BehindCamera,
    #[error("the pixel position cannot be projected onto the projection plane")]
    NotOnProjectionPlane,
    #[error("camera matrix is not invertible")]
    NotInvertible,
}
