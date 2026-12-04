use color_eyre::{Result, eyre::eyre};
use image::RgbImage;
use types::nv12_image::Nv12Image;

use crate::state::CameraFrame;

pub(super) fn decode_camera_frame(image: Nv12Image) -> Result<CameraFrame> {
    let rgb_image: RgbImage = image
        .into_ros_image(Default::default())
        .try_into()
        .map_err(|error| eyre!("failed to decode camera image: {error}"))?;
    let width = rgb_image.width();
    let height = rgb_image.height();
    let rgba = rgb_image
        .into_vec()
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
        .collect();

    Ok(CameraFrame {
        sequence: 0,
        width,
        height,
        rgba,
    })
}
