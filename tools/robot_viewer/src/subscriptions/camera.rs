use color_eyre::{Result, eyre::WrapErr};
use types::nv12_image::Nv12Image;

use crate::state::CameraFrame;

pub(super) fn decode_camera_frame(image: Nv12Image) -> Result<CameraFrame> {
    Ok(CameraFrame {
        sequence: 0,
        width: image.width,
        height: image.height,
        rgba: image.to_rgba().wrap_err("failed to decode camera image")?,
    })
}
