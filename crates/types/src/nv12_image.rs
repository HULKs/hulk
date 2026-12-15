use ros_z::Message;
use ros2::{sensor_msgs::image::Image, std_msgs::header::Header};
use serde::{Deserialize, Serialize};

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
    pub fn into_ros_image(self, header: Header) -> Image {
        Image {
            header,
            height: self.height,
            width: self.width,
            encoding: "nv12".into(),
            is_bigendian: 0,
            step: self.width,
            data: self.data,
        }
    }
}
