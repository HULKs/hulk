mod audio;
mod behavior_tree;
mod image;
mod map;
#[allow(dead_code)]
mod map_observation;
mod parameter;
mod plot;
mod sample;
mod text;
mod timeline;

pub use audio::AudioPanel;
pub use behavior_tree::BehaviorTreePanel;
pub use image::ImagePanel;
pub use map::MapPanel;
pub use parameter::ParameterPanel;
pub use plot::PlotPanel;
pub use text::TextPanel;
pub use timeline::TimelinePanel;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ros_z::{Message, message::WireEncoder, time::Time};
    use ros_z_debug::query::{RawRecord, TopicInfo, plan::Sample};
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
}
