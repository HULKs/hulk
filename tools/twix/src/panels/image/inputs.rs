//! Overlay declarations and typed decoding. Temporal selection belongs to the
//! shared query-plan evaluator, not to the renderer.
use color_eyre::{Report, eyre::bail};
use ros_z::{Message, time::Time};
use ros_z_debug::{
    SampleRecord, TargetIdentity, TopicReference,
    query::{
        TemporalMatch, TimeEncoding, TimeProjection, decode_record,
        plan::{InputSpec, Sample, Selection, Source, State, TopicSource},
    },
};
use std::{iter::once, sync::Arc};

use crate::panels::sample::{SampleIdentity, same_inputs};

pub(super) struct OverlayInput {
    pub source: TopicSource,
    fallback: Option<TopicSource>,
    pub selection: Selection,
    pub prefer_frame: bool,
    pub require_frame: bool,
}

impl OverlayInput {
    pub fn wrapped<T: Message>(topic: &str, selection: Selection) -> Self {
        Self::new::<T>(
            topic,
            selection,
            TimeProjection::field(".time", TimeEncoding::RosZTime).expect("overlay timestamp"),
        )
    }

    pub fn new<T: Message>(topic: &str, selection: Selection, projection: TimeProjection) -> Self {
        let mut source = TopicSource::new(topic, projection);
        source.expected_type = Some(T::type_info());
        Self {
            source,
            fallback: None,
            selection,
            prefer_frame: false,
            require_frame: false,
        }
    }

    pub fn prefer_frame(mut self) -> Self {
        self.prefer_frame = true;
        self
    }

    pub fn into_spec(mut self, namespace: &str) -> Result<InputSpec, Report> {
        let target = TargetIdentity::new(namespace)?;
        for source in once(&mut self.source).chain(self.fallback.iter_mut()) {
            source.topic = TopicReference::new(&source.topic)?.resolve(&target)?;
        }
        Ok(InputSpec {
            source: Source::first_present(once(self.source).chain(self.fallback)),
            selection: self.selection,
        })
    }
}

#[derive(Default)]
pub(super) struct OverlayInputs {
    states: Vec<State<Vec<Sample>>>,
    errors: Vec<String>,
}

impl OverlayInputs {
    pub fn update(&mut self, inputs: &[State<Vec<Sample>>]) -> bool {
        let same = same_inputs(&self.states, inputs, |a, b| {
            SampleIdentity::from(a) == SampleIdentity::from(b)
        });
        if !same {
            inputs.clone_into(&mut self.states);
        }
        !same
    }

    pub fn clear(&mut self) {
        self.states.clear();
        self.errors.clear();
    }

    pub fn begin_prepare(&mut self) {
        self.errors.clear();
    }

    pub fn errors(&self) -> impl Iterator<Item = &str> {
        self.errors
            .iter()
            .map(String::as_str)
            .chain(self.states.iter().filter_map(|state| match state {
                State::Failed(error) => Some(error.as_str()),
                _ => None,
            }))
    }

    pub fn decode<T: Message>(
        &mut self,
        slot: usize,
        time: Time,
    ) -> Result<Option<TemporalMatch<Arc<SampleRecord<T>>>>, Report> {
        let result = (|| {
            let Some(state) = self.states.get(slot) else {
                return Ok(None);
            };
            let records = match state {
                State::Pending => return Ok(None),
                State::Failed(error) => bail!(error.clone()),
                State::Ready(records) => records,
            };
            Ok(match records.as_slice() {
                [] => None,
                [one] => {
                    let sample = decode_record(&one.record, &one.topic)?;
                    Some(if one.record.time == time {
                        TemporalMatch::Exact(sample)
                    } else {
                        TemporalMatch::Before(sample)
                    })
                }
                [before, after] => Some(TemporalMatch::Bracket {
                    before: decode_record(&before.record, &before.topic)?,
                    after: decode_record(&after.record, &after.topic)?,
                }),
                _ => bail!("overlay expected a single match or bracket"),
            })
        })();
        if let Err(error) = &result {
            self.errors.push(format!("{error:#}"));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{super::tests::raw_sample, *};

    #[test]
    fn optional_decode_errors_remain_visible_and_identity_changes_invalidate_inputs() {
        let sample = raw_sample("/input", 1, 10, 20, &7u64);
        let mut inputs = OverlayInputs::default();
        assert!(inputs.update(&[State::Ready(vec![sample.clone()])]));
        assert!(!inputs.update(&[State::Ready(vec![sample.clone()])]));
        assert!(
            inputs
                .decode::<u32>(0, Time::from_nanos(10))
                .ok()
                .flatten()
                .is_none()
        );
        assert!(
            inputs
                .errors()
                .any(|error| error.contains("schema does not match"))
        );
        assert_eq!(
            inputs
                .decode::<u64>(0, Time::from_nanos(10))
                .unwrap()
                .unwrap()
                .last()
                .value,
            7
        );
        let mut changed = sample.clone();
        Arc::make_mut(&mut changed.record).publication = Some(([2; 16], 1));
        assert!(inputs.update(&[State::Ready(vec![changed])]));
        assert!(inputs.update(&[State::Failed("unavailable".into())]));
        assert!(inputs.errors().any(|error| error == "unavailable"));
        inputs.clear();
        assert!(inputs.errors().next().is_none());
    }
}
