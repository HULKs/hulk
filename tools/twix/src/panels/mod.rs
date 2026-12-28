mod audio;
mod behavior_tree;
mod camera;
mod field_markings;
mod image;
mod localized_image;
mod map;
mod map_3d;
mod map_observation;
mod parameter;
mod plot;
mod sample;
mod text;
mod timeline;

pub use audio::AudioPanel;
pub use behavior_tree::BehaviorTreePanel;
pub use image::ImagePanel;
pub(crate) use image::register_field_renderer;
pub use map::MapPanel;
pub use map_3d::Map3DPanel;
pub use parameter::ParameterPanel;
pub use plot::PlotPanel;
pub use text::TextPanel;
pub use timeline::TimelinePanel;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use linear_algebra::Isometry3;
    use ros_z::{Message, message::WireEncoder, time::Time};
    use ros_z_debug::query::{RawRecord, TopicInfo, plan::Sample};
    use types::localization::{
        LocalizationEstimate, LocalizationState, LocalizationStatus, PoseEstimate,
    };

    pub(super) fn raw_sample<T: Message>(
        topic: &str,
        id: u64,
        time: i64,
        source_time: i64,
        value: &T,
    ) -> Sample {
        Sample {
            topic: TopicInfo {
                name: topic.into(),
                type_info: T::type_info(),
                schema: None,
                error: None,
            },
            record: Arc::new(RawRecord {
                publication: None,
                id,
                time: Time::from_nanos(time),
                source_time: Time::from_nanos(source_time),
                log_time: None,
                data: T::Codec::serialize(value).unwrap().into(),
            }),
        }
    }

    pub(super) fn sample<T: Message>(topic: &str, id: u64, time: i64, value: &T) -> Sample {
        raw_sample(topic, id, time, time, value)
    }

    pub(super) fn tracking_estimate(time: i64, x: f64) -> LocalizationEstimate {
        LocalizationEstimate {
            state: LocalizationState::Tracking,
            time: Time::from_nanos(time),
            epoch: 1,
            generation: 2,
            robot_to_local: PoseEstimate {
                pose: Isometry3::identity(),
                covariance: Default::default(),
            },
            robot_to_field: Some(PoseEstimate {
                pose: Isometry3::wrap(nalgebra::Isometry3::translation(x, 0.0, 0.0)),
                covariance: Default::default(),
            }),
        }
    }

    pub(super) fn tracking_status(time: i64) -> LocalizationStatus {
        LocalizationStatus {
            time: Time::from_nanos(time),
            epoch: 1,
            generation: 2,
            state: LocalizationState::Tracking,
            heading: None,
        }
    }
}
