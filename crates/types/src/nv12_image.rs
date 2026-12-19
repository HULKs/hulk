use color_eyre::{
    Result,
    eyre::{OptionExt, ensure},
};
use ros_z::Message;
use serde::{Deserialize, Serialize};
use yuv::{YuvBiPlanarImage, YuvConversionMode, YuvRange, YuvStandardMatrix, yuv_nv12_to_rgba};

/// Tightly packed NV12 with a full-resolution Y plane followed by interleaved UV.
#[derive(Clone, Debug, Deserialize, Serialize, Message)]
pub struct Nv12Image {
    pub width: u32,
    pub height: u32,
    pub frame_identifier: u32,
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

impl Nv12Image {
    /// Decode limited-range BT.709 video into tightly packed, opaque RGBA pixels.
    pub fn to_rgba(&self) -> Result<Vec<u8>> {
        let (width, height) = (self.width, self.height);
        ensure!(
            width > 0 && height > 0 && width.is_multiple_of(2) && height.is_multiple_of(2),
            "NV12 requires nonzero even dimensions, got {width}x{height}"
        );
        let stride = width.checked_mul(4).ok_or_eyre("RGBA row size overflow")?;
        let len = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_eyre("RGBA image size overflow")?;
        let y_len = len / 4;
        ensure!(
            self.data.len() == y_len + y_len / 2,
            "invalid NV12 buffer for {width}x{height}: {} bytes",
            self.data.len()
        );

        let (y_plane, uv_plane) = self.data.split_at(y_len);
        let mut rgba = vec![0; len];
        yuv_nv12_to_rgba(
            &YuvBiPlanarImage {
                y_plane,
                y_stride: width,
                uv_plane,
                uv_stride: width,
                width,
                height,
            },
            &mut rgba,
            stride,
            YuvRange::Limited,
            YuvStandardMatrix::Bt709,
            YuvConversionMode::Balanced,
        )?;
        Ok(rgba)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_layouts_before_allocating_pixels() {
        for (width, height, len) in [
            (0, 2, 0),
            (3, 2, 9),
            (2, 3, 9),
            (2, 2, 5),
            (2, 2, 7),
            (u32::MAX - 1, 2, 0),
        ] {
            let image = Nv12Image {
                width,
                height,
                frame_identifier: 0,
                data: vec![0; len],
            };
            assert!(image.to_rgba().is_err());
        }
    }
}
