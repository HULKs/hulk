use color_eyre::Result;
use ros_z::{Message, TypeInfo, time::Time};
use ros_z_debug::query::{
    TimeEncoding, TimeProjection,
    plan::{InputSpec, Sample, Selection, State, TopicSource},
};

pub(super) fn source<T: Message>(topic: &str, projection: TimeProjection) -> TopicSource {
    let mut source = TopicSource::new(topic, projection);
    source.expected_type = Some(T::type_info());
    source
}

pub(super) fn timed_input<T: Message>(topic: &str, selection: Selection) -> Result<InputSpec> {
    let time = TimeProjection::field(".time", TimeEncoding::RosZTime)?;
    Ok(InputSpec {
        source: source::<T>(topic, time).into(),
        selection,
    })
}

/// Cache only metadata; compare incoming samples without copying their topic.
pub(super) struct SampleIdentity {
    topic: String,
    pub type_info: TypeInfo,
    record: RecordIdentity,
}

impl From<&Sample> for SampleIdentity {
    fn from(sample: &Sample) -> Self {
        Self {
            topic: sample.topic.name.clone(),
            type_info: sample.topic.type_info.clone(),
            record: record_identity(sample),
        }
    }
}

impl SampleIdentity {
    pub fn time(&self) -> Time {
        self.record.time
    }

    pub fn matches(&self, sample: &Sample) -> bool {
        self.record == record_identity(sample)
            && self.topic == sample.topic.name
            && self.type_info == sample.topic.type_info
    }
}

// Each input slot has a fixed topic within a bound plan.
#[derive(Clone, Copy, PartialEq)]
struct RecordIdentity {
    id: u64,
    time: Time,
    publication: Option<([u8; 16], i64)>,
}

fn record_identity(sample: &Sample) -> RecordIdentity {
    let record = &sample.record;
    RecordIdentity {
        id: record.id,
        time: record.time,
        publication: record.publication,
    }
}

pub(super) struct InputIdentity(Vec<State<Vec<RecordIdentity>>>);

impl InputIdentity {
    pub fn new(inputs: &[State<Vec<Sample>>]) -> Self {
        Self(
            inputs
                .iter()
                .map(|input| match input {
                    State::Pending => State::Pending,
                    State::Failed(error) => State::Failed(error.clone()),
                    State::Ready(samples) => {
                        State::Ready(samples.iter().map(record_identity).collect())
                    }
                })
                .collect(),
        )
    }

    pub fn matches(&self, inputs: &[State<Vec<Sample>>]) -> bool {
        self.0.len() == inputs.len()
            && self.0.iter().zip(inputs).all(|pair| match pair {
                (State::Pending, State::Pending) => true,
                (State::Failed(a), State::Failed(b)) => a == b,
                (State::Ready(keys), State::Ready(samples)) => {
                    keys.iter().copied().eq(samples.iter().map(record_identity))
                }
                _ => false,
            })
    }
}
