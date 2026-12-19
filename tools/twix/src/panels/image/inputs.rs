use std::sync::Arc;

use color_eyre::{Result, eyre::bail};
use ros_z::Message;
use ros_z_debug::{
    SampleRecord,
    query::{
        decode_record,
        plan::{InputSpec, Sample, State},
    },
};

pub(super) struct OverlayInput {
    pub spec: InputSpec,
    pub tracked: bool,
}

pub(super) fn tracked(spec: InputSpec) -> OverlayInput {
    OverlayInput {
        spec,
        tracked: true,
    }
}

pub(super) fn untracked(spec: InputSpec) -> OverlayInput {
    OverlayInput {
        spec,
        tracked: false,
    }
}

pub(super) fn samples(state: &State<Vec<Sample>>) -> Result<&[Sample]> {
    match state {
        State::Ready(samples) => Ok(samples),
        State::Failed(error) => bail!("{error}"),
        State::Pending => Ok(&[]),
    }
}

pub(super) fn single<T: Message>(
    state: &State<Vec<Sample>>,
) -> Result<Option<Arc<SampleRecord<T>>>> {
    match samples(state)? {
        [] => Ok(None),
        [sample] => Ok(Some(decode_record(&sample.record, &sample.topic)?)),
        _ => bail!("expected a single overlay sample"),
    }
}

#[cfg(test)]
mod tests {
    use super::{super::tests::raw_sample, *};
    use crate::panels::sample::{InputIdentity, SampleIdentity};

    #[test]
    fn decode_errors_remain_visible_and_publication_changes_identity() {
        let sample = raw_sample("/input", 1, 10, 20, &7u64);
        assert!(single::<u32>(&State::Ready(vec![sample.clone()])).is_err());
        let mut changed = sample.clone();
        Arc::make_mut(&mut changed.record).publication = Some(([2; 16], 1));
        assert!(!SampleIdentity::from(&sample).matches(&changed));
        let inputs = [
            State::Pending,
            State::Ready(vec![sample]),
            State::Failed("first".into()),
        ];
        let cached = InputIdentity::new(&inputs);
        assert!(cached.matches(&inputs));
        for (slot, update) in [
            State::Ready(vec![]),
            State::Ready(vec![changed]),
            State::Failed("second".into()),
        ]
        .into_iter()
        .enumerate()
        {
            let mut updated = inputs.clone();
            updated[slot] = update;
            assert!(!cached.matches(&updated));
        }
    }
}
