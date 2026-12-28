use ros_z::{TypeInfo, time::Time};
use ros_z_debug::query::plan::Sample;

/// Cache only metadata; compare incoming samples without copying their topic.
pub(super) struct SampleIdentity {
    topic: String,
    pub type_info: TypeInfo,
    id: u64,
    time: Time,
    publication: Option<([u8; 16], i64)>,
}

impl From<&Sample> for SampleIdentity {
    fn from(sample: &Sample) -> Self {
        Self {
            topic: sample.topic.name.clone(),
            type_info: sample.topic.type_info.clone(),
            id: sample.record.id,
            time: sample.record.time,
            publication: sample.record.publication,
        }
    }
}

impl SampleIdentity {
    pub fn time(&self) -> Time {
        self.time
    }

    pub fn matches(&self, sample: &Sample) -> bool {
        self.id == sample.record.id
            && self.time == sample.record.time
            && self.publication == sample.record.publication
            && self.topic == sample.topic.name
            && self.type_info == sample.topic.type_info
    }
}
