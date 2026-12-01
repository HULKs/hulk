use std::borrow::Cow;

use ros_z::{TypeInfo, time::Time};
use ros_z_debug::query::plan::{Sample, State};

/// Borrow for comparisons; cache only the identity, not the wire payload.
#[derive(PartialEq, Eq)]
pub(super) struct SampleIdentity<'a> {
    topic: Cow<'a, str>,
    type_info: Cow<'a, TypeInfo>,
    publication: Option<([u8; 16], i64)>,
    id: u64,
    pub time: Time,
}

impl<'a> From<&'a Sample> for SampleIdentity<'a> {
    fn from(sample: &'a Sample) -> Self {
        Self {
            topic: Cow::Borrowed(&sample.topic.name),
            type_info: Cow::Borrowed(&sample.topic.type_info),
            publication: sample.record.publication,
            id: sample.record.id,
            time: sample.record.time,
        }
    }
}

impl SampleIdentity<'_> {
    pub fn type_name(&self) -> &str {
        &self.type_info.name
    }

    pub fn into_owned(self) -> SampleIdentity<'static> {
        SampleIdentity {
            topic: Cow::Owned(self.topic.into_owned()),
            type_info: Cow::Owned(self.type_info.into_owned()),
            publication: self.publication,
            id: self.id,
            time: self.time,
        }
    }
}

pub(super) fn same_inputs<T>(
    cached: &[State<Vec<T>>],
    inputs: &[State<Vec<Sample>>],
    same_sample: impl Fn(&T, &Sample) -> bool,
) -> bool {
    cached.len() == inputs.len()
        && cached.iter().zip(inputs).all(|(a, b)| match (a, b) {
            (State::Pending, State::Pending) => true,
            (State::Failed(a), State::Failed(b)) => a == b,
            (State::Ready(a), State::Ready(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_sample(a, b))
            }
            _ => false,
        })
}
