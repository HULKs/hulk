use std::future::ready;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use std::{boxed::Box, future::Future, pin::Pin};

use color_eyre::Result;

use ros_z::prelude::*;
use ros_z::{qos::QosDurability, time::Time};
use ros2::sensor_msgs::camera_info::CameraInfo;
use types::{nv12_image::Nv12Image, side::Side, stereo_camera_info::StereoCameraInfo};
use x5_receiver::receiver::X5Receiver;

const X5_ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 127, 10)), 7654);

pub fn run_boxed(ctx: Arc<Context>) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
    Box::pin(run(ctx))
}

async fn run(ctx: Arc<Context>) -> Result<()> {
    let node = ctx.create_node("image_receiver").build().await?;

    let left_image_pub = node
        .publisher::<Nv12Image>("inputs/left_image")
        .build()
        .await?;
    let right_image_pub = node
        .publisher::<Nv12Image>("inputs/right_image")
        .build()
        .await?;
    let camera_info_qos = QosProfile {
        durability: QosDurability::TransientLocal,
        ..Default::default()
    };
    let camera_info_pub = node
        .publisher::<CameraInfo>("inputs/camera_info")
        .qos(camera_info_qos)
        .build()
        .await?;
    let stereo_camera_info_pub = node
        .publisher::<StereoCameraInfo>("inputs/stereo_camera_info")
        .qos(camera_info_qos)
        .build()
        .await?;
    let mut receiver = X5Receiver::new(X5_ADDRESS);
    let camera_info = receiver.camera_info.recv().await;
    let timestamp = node.clock().now();
    let stereo_camera_info = StereoCameraInfo {
        left: camera_info.left_camera_info(),
        right: camera_info.right_camera_info(),
    };

    camera_info_pub
        .publish(timestamp, &stereo_camera_info.left)
        .await?;
    stereo_camera_info_pub
        .publish(timestamp, &stereo_camera_info)
        .await?;

    loop {
        let (side, frame) = tokio::select! {
            frame = receiver.left.recv() => (Side::Left, frame),
            frame = receiver.right.recv() => (Side::Right, frame),
        };

        let capture_time = Duration::from_nanos(frame.header.timestamp_nanoseconds);
        let source_time = Time::zero() + capture_time;
        let image = Nv12Image {
            width: frame.header.width.into(),
            height: frame.header.height.into(),
            frame_identifier: frame.header.frame_identifier,
            data: frame.nv12_data,
        };
        match side {
            Side::Left => left_image_pub.publish(source_time, &image).await?,
            Side::Right => {
                right_image_pub
                    .publish_if_subscribed(source_time, || ready(&image))
                    .await?;
            }
        }
    }
}
