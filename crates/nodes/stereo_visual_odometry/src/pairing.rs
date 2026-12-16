use ros_z::pubsub::{Received, Subscriber};
use types::nv12_image::Nv12Image;

/// Merge the two ordered camera streams, advancing only the lagging side.
pub(super) async fn recv_stereo_pair(
    left_sub: &Subscriber<Nv12Image>,
    right_sub: &Subscriber<Nv12Image>,
) -> ros_z::Result<(Received<Nv12Image>, Received<Nv12Image>)> {
    let (mut left, mut right) = tokio::try_join!(
        left_sub.recv_with_metadata(),
        right_sub.recv_with_metadata()
    )?;

    while left.frame_identifier != right.frame_identifier {
        // Across wraparound, 0 follows u32::MAX. This assumes less than half a cycle of skew.
        let distance = left.frame_identifier.wrapping_sub(right.frame_identifier) as i32;
        if distance < 0 {
            left = left_sub.recv_with_metadata().await?;
        } else {
            right = right_sub.recv_with_metadata().await?;
        }
    }
    Ok((left, right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ros_z::{prelude::ContextBuilder, time::Time};
    use std::time::Duration;

    async fn check_pair(
        left_ids: &[u32],
        right_ids: &[u32],
        expected: u32,
    ) -> color_eyre::Result<()> {
        let context = ContextBuilder::isolated_for_test().build().await?;
        let node = context.create_node("stereo_pairing").build().await?;
        let left_sub = node.subscriber::<Nv12Image>("left").build().await?;
        let right_sub = node.subscriber::<Nv12Image>("right").build().await?;
        let timeout = Duration::from_secs(5);

        // Queue the test sequences before receiving so each step of the merge is deterministic.
        for (topic, ids, offset) in [("right", right_ids, 1), ("left", left_ids, 0)] {
            let publisher = node.publisher::<Nv12Image>(topic).build().await?;
            assert!(publisher.wait_for_subscribers(1, timeout).await);
            for &id in ids {
                let image = Nv12Image {
                    width: 2,
                    height: 2,
                    frame_identifier: id,
                    data: vec![0; 6],
                };
                publisher
                    .publish(Time::from_nanos(i64::from(id) * 2 + offset), &image)
                    .await?;
            }
        }

        let (left, right) =
            tokio::time::timeout(timeout, recv_stereo_pair(&left_sub, &right_sub)).await??;
        assert_eq!(left.frame_identifier, expected);
        assert_eq!(right.frame_identifier, expected);
        assert_eq!(left.source_time, Time::from_nanos(i64::from(expected) * 2));
        assert_eq!(
            right.source_time,
            Time::from_nanos(i64::from(expected) * 2 + 1)
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn right_first_preserves_both_capture_times() -> color_eyre::Result<()> {
        check_pair(&[12], &[12, 13], 12).await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn skips_missing_frames_on_both_sides() -> color_eyre::Result<()> {
        check_pair(&[5, 6, 9], &[7, 9], 9).await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn catches_up_across_frame_counter_wrap() -> color_eyre::Result<()> {
        check_pair(&[u32::MAX, 0], &[0], 0).await?;
        check_pair(&[0], &[u32::MAX, 0], 0).await
    }
}
