use std::collections::BTreeMap;
use std::future::ready;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use std::{boxed::Box, future::Future, pin::Pin};

use color_eyre::Result;

use ros_z::prelude::*;
use ros_z::{qos::QosDurability, time::Time};
use ros2::{
    builtin_interfaces::time::Time as RosTime,
    sensor_msgs::{camera_info::CameraInfo, image::Image},
    std_msgs::header::Header,
};
use types::{
    nv12_image::Nv12Image, stereo_camera_info::StereoCameraInfo, stereo_image_pair::StereoImagePair,
};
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
    let camera_info_pub = node
        .publisher::<CameraInfo>("inputs/camera_info")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;
    let stereo_camera_info_pub = node
        .publisher::<StereoCameraInfo>("inputs/stereo_camera_info")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;
    let stereo_image_pair_pub = node
        .publisher::<StereoImagePair>("inputs/stereo_image_pair")
        .build()
        .await?;

    let mut receiver = X5Receiver::new(X5_ADDRESS);
    let camera_info = receiver.camera_info.recv().await;
    let stereo_camera_info = StereoCameraInfo {
        left: camera_info.left_camera_info(),
        right: camera_info.right_camera_info(),
    };

    let mut camera_info_timer = node.clock().interval(Duration::from_secs(1));
    let mut stereo_image_pairer = StereoImagePairer::default();

    loop {
        let (side, frame) = tokio::select! {
            frame = receiver.left.recv() => (CameraSide::Left, frame),
            frame = receiver.right.recv() => (CameraSide::Right, frame),
            _ = camera_info_timer.tick() => {
                camera_info_pub
                    .publish(node.clock().now(), &stereo_camera_info.left)
                    .await?;
                stereo_camera_info_pub
                    .publish(node.clock().now(), &stereo_camera_info)
                    .await?;
                continue
            }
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
            CameraSide::Left => left_image_pub.publish(source_time, &image).await?,
            CameraSide::Right => {
                right_image_pub
                    .publish_if_subscribed(source_time, || ready(&image))
                    .await?;
            }
        }

        if !stereo_image_pair_pub.has_subscribers() {
            stereo_image_pairer.clear();
            continue;
        }

        let Some((left_time, stereo_image_pair)) =
            stereo_image_pairer.insert(side, capture_time, image)
        else {
            continue;
        };
        stereo_image_pair_pub
            .publish(Time::zero() + left_time, &stereo_image_pair)
            .await?;
    }
}

#[derive(Clone, Copy)]
enum CameraSide {
    Left,
    Right,
}

#[derive(Default)]
struct StereoImagePairer {
    pending_left: BTreeMap<u32, (Duration, Nv12Image)>,
    pending_right: BTreeMap<u32, (Duration, Nv12Image)>,
    latest_frame_identifier: u32,
}

impl StereoImagePairer {
    const MAX_UNMATCHED_FRAME_AGE: u32 = 8;

    fn insert(
        &mut self,
        side: CameraSide,
        capture_time: Duration,
        image: Nv12Image,
    ) -> Option<(Duration, StereoImagePair)> {
        let frame_identifier = image.frame_identifier;
        let frame = (capture_time, image);
        self.update_latest_frame_identifier(frame_identifier);

        let (remove_from, insert_in) = match side {
            CameraSide::Left => (&mut self.pending_right, &mut self.pending_left),
            CameraSide::Right => (&mut self.pending_left, &mut self.pending_right),
        };

        let Some(other) = remove_from.remove(&frame_identifier) else {
            insert_in.insert(frame_identifier, frame);
            self.expire_old_frames();
            return None;
        };

        self.expire_old_frames();

        let (left, right) = match side {
            CameraSide::Left => (frame, other),
            CameraSide::Right => (other, frame),
        };

        Some((
            left.0,
            StereoImagePair {
                frame_identifier,
                left: stereo_image(left),
                right: stereo_image(right),
            },
        ))
    }

    fn clear(&mut self) {
        self.pending_left.clear();
        self.pending_right.clear();
    }

    fn update_latest_frame_identifier(&mut self, frame_identifier: u32) {
        self.latest_frame_identifier = self.latest_frame_identifier.max(frame_identifier);
    }

    fn expire_old_frames(&mut self) {
        let cutoff = self
            .latest_frame_identifier
            .saturating_sub(Self::MAX_UNMATCHED_FRAME_AGE);
        self.pending_left
            .retain(|frame_identifier, _| *frame_identifier >= cutoff);
        self.pending_right
            .retain(|frame_identifier, _| *frame_identifier >= cutoff);
    }
}

fn stereo_image((time, image): (Duration, Nv12Image)) -> Image {
    image.into_ros_image(Header {
        stamp: RosTime {
            sec: time.as_secs().min(i32::MAX as u64) as i32,
            nanosec: time.subsec_nanos(),
        },
        frame_id: "x5".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_pair_uses_left_capture_time_in_either_arrival_order() {
        let image = |value| Nv12Image {
            width: 2,
            height: 2,
            frame_identifier: 42,
            data: vec![value; 6],
        };
        let left_time = Duration::from_nanos(5);
        let right_time = Duration::from_nanos(9);
        for sides in [
            [CameraSide::Left, CameraSide::Right],
            [CameraSide::Right, CameraSide::Left],
        ] {
            let mut pairer = StereoImagePairer::default();
            let [first, second] = sides.map(|side| match side {
                CameraSide::Left => pairer.insert(side, left_time, image(1)),
                CameraSide::Right => pairer.insert(side, right_time, image(2)),
            });
            assert!(first.is_none());
            let (time, pair) = second.unwrap();
            assert_eq!(time, left_time);
            assert_eq!(pair.left.header.stamp.nanosec, 5);
            assert_eq!(pair.right.header.stamp.nanosec, 9);
            assert_eq!(pair.left.data, [1; 6]);
            assert_eq!(pair.right.data, [2; 6]);
        }
    }
}
