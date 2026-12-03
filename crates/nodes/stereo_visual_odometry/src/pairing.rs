use std::collections::BTreeMap;

use types::{nv12_image::Nv12Image, side::Side, time_wrapper::TimeWrapper};

type Frame = TimeWrapper<Nv12Image>;

#[derive(Default)]
pub(super) struct StereoImagePairer {
    pending: BTreeMap<u32, (Side, Frame)>,
    latest: Option<u32>,
}

impl StereoImagePairer {
    const MAX_UNMATCHED_FRAME_AGE: u32 = 8;

    pub(super) fn insert(&mut self, side: Side, frame: Frame) -> Option<(Frame, Frame)> {
        let id = frame.inner.frame_identifier;
        let latest = self.latest.get_or_insert(id);
        if (id.wrapping_sub(*latest) as i32) > 0 {
            *latest = id;
            self.pending
                .retain(|id, _| latest.wrapping_sub(*id) <= Self::MAX_UNMATCHED_FRAME_AGE);
        }
        if latest.wrapping_sub(id) > Self::MAX_UNMATCHED_FRAME_AGE {
            return None;
        }

        if let Some((other_side, other)) = self.pending.remove(&id)
            && side != other_side
        {
            return Some(match side {
                Side::Left => (frame, other),
                Side::Right => (other, frame),
            });
        }
        self.pending.insert(id, (side, frame));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ros_z::time::Time;

    fn frame(frame_identifier: u32, nanos: i64) -> Frame {
        Frame {
            time: Time::from_nanos(nanos),
            inner: Nv12Image {
                width: 2,
                height: 2,
                frame_identifier,
                data: vec![0; 6],
            },
        }
    }

    #[test]
    fn right_first_preserves_both_capture_times() {
        let mut pairer = StereoImagePairer::default();
        assert!(pairer.insert(Side::Right, frame(12, 40)).is_none());
        assert!(pairer.insert(Side::Left, frame(13, 50)).is_none());
        let (left, right) = pairer.insert(Side::Left, frame(12, 39)).unwrap();
        assert_eq!(left.inner.frame_identifier, right.inner.frame_identifier);
        assert_eq!(left.time, Time::from_nanos(39));
        assert_eq!(right.time, Time::from_nanos(40));
    }

    #[test]
    fn missing_mate_expires_across_frame_counter_wrap() {
        let mut pairer = StereoImagePairer::default();
        for offset in 0..=9 {
            assert!(
                pairer
                    .insert(Side::Left, frame(u32::MAX.wrapping_add(offset), 0))
                    .is_none()
            );
        }
        assert!(pairer.insert(Side::Right, frame(u32::MAX, 1)).is_none());
        assert!(pairer.insert(Side::Right, frame(0, 2)).is_some());
    }
}
