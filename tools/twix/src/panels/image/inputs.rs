use std::sync::Arc;

use color_eyre::{Result, eyre::bail};
use ros_z::{Message, time::Time};
use ros_z_debug::{
    SampleRecord, TargetIdentity,
    query::{
        Cursor, CursorHandle, PlanObservation, PlanSnapshot, TimeEncoding, TimeProjection,
        TypedPlanObservation, decode_record,
        plan::{self, Sample, Selection, Source, State, TopicSource, Value},
    },
};

use crate::{
    panel::PanelUiContext,
    panels::map_observation::source,
    repaint::{ObservationRepaint, RepaintOnUpdates},
};

use crate::panels::sample::SampleIdentity;

pub(super) fn wrapped() -> Result<TimeProjection> {
    Ok(TimeProjection::field(".time", TimeEncoding::RosZTime)?)
}

pub(super) fn topic<T: Message>(
    context: &PanelUiContext<'_>,
    name: &str,
    projection: TimeProjection,
) -> Result<TopicSource> {
    source::<T>(
        &TargetIdentity::new(context.backend.namespace())?,
        name,
        projection,
    )
}

pub(super) enum Update {
    Pending,
    Changed,
    Unchanged,
}

pub(super) struct Input {
    cursor: CursorHandle,
    observation: PlanObservation,
    snapshot: Option<Arc<PlanSnapshot>>,
    latest: Option<(TypedPlanObservation<Option<Time>>, ObservationRepaint)>,
    _repaint: ObservationRepaint,
}

impl Input {
    pub fn tracked<T: Message>(
        context: &PanelUiContext<'_>,
        name: &str,
        projection: TimeProjection,
        selection: Selection,
    ) -> Result<Self> {
        let source = topic::<T>(context, name, projection)?;
        let mut input = Self::new(context, source.clone(), selection)?;
        let connection = context.backend.query_connection();
        if connection.cursor.position().cursor == Cursor::Live {
            let latest = Source::from(source)
                .latest(plan::cursor())
                .effective_time()
                .observe(connection.backend, connection.cursor)?;
            let repaint = latest.raw().repaint_on_updates(context);
            input.latest = Some((latest, repaint));
        }
        Ok(input)
    }

    pub fn watermark(&self) -> Option<Time> {
        match self.latest.as_ref()?.0.snapshot().state {
            State::Ready(time) => time,
            _ => None,
        }
    }

    pub fn new(
        context: &PanelUiContext<'_>,
        source: TopicSource,
        selection: Selection,
    ) -> Result<Self> {
        let connection = context.backend.query_connection();
        let cursor = CursorHandle::new(connection.cursor.position().cursor);
        let plan = Source::from(source)
            .select(selection, plan::cursor())
            .plan();
        let observation = connection.backend.observe(cursor.clone(), plan)?;
        Ok(Self {
            cursor,
            _repaint: observation.repaint_on_updates(context),
            observation,
            snapshot: None,
            latest: None,
        })
    }

    pub fn request(&mut self, time: Time) -> Update {
        self.cursor.set(Cursor::At(time));
        let status = self.observation.status();
        let evaluation = &status.snapshot.evaluation;
        if !status.current
            || matches!(evaluation.state, State::Pending)
            || (matches!(evaluation.state, State::Ready(_)) && !evaluation.settled())
        {
            self.snapshot = None;
            return Update::Pending;
        }
        let unchanged = self.snapshot.as_ref().is_some_and(|old| {
            Arc::ptr_eq(old, &status.snapshot) || same_selection(old, &status.snapshot)
        });
        self.snapshot = Some(status.snapshot);
        if unchanged {
            Update::Unchanged
        } else {
            Update::Changed
        }
    }

    pub fn samples(&self) -> Result<&[Sample]> {
        match self
            .snapshot
            .as_ref()
            .map(|snapshot| &snapshot.evaluation.state)
        {
            Some(State::Ready(Value::Records(samples))) => Ok(samples),
            Some(State::Failed(error)) => bail!("{error}"),
            _ => bail!("overlay samples not ready"),
        }
    }

    pub fn single<T: Message>(&self) -> Result<Option<Arc<SampleRecord<T>>>> {
        decode_single(self.samples()?)
    }
}

fn same_selection(old: &PlanSnapshot, new: &PlanSnapshot) -> bool {
    // Interpolation changes with the image time even when both endpoints stay the same.
    if old.revision != new.revision {
        return false;
    }
    match (&old.evaluation.state, &new.evaluation.state) {
        (State::Ready(Value::Records(a)), State::Ready(Value::Records(b))) => a
            .iter()
            .map(SampleIdentity::from)
            .eq(b.iter().map(SampleIdentity::from)),
        _ => false,
    }
}

// A candidate may never reach the screen. Only replace decoded data when its texture is painted.
pub(super) struct Display<T> {
    update: Option<Time>,
    displayed: Option<(Time, Result<Option<T>, String>)>,
}

impl<T> Default for Display<T> {
    fn default() -> Self {
        Self {
            update: None,
            displayed: None,
        }
    }
}

impl<T> Display<T> {
    pub fn ready(&mut self, time: Time, updates: impl IntoIterator<Item = Update>) -> bool {
        let mut changed = false;
        let mut ready = true;
        for update in updates {
            match update {
                Update::Changed => changed = true,
                Update::Unchanged => {}
                Update::Pending => ready = false,
            }
        }
        if !ready {
            self.update = None;
        } else if changed {
            self.update = Some(time);
        }
        ready
    }

    pub fn get(
        &mut self,
        time: Time,
        decode: impl FnOnce() -> Result<Option<T>>,
    ) -> Result<Option<&T>> {
        if self.update == Some(time) {
            self.update = None;
            self.displayed = Some((time, decode().map_err(|error| format!("{error:#}"))));
        }
        match &self.displayed {
            Some((shown, value)) if *shown == time => match value {
                Ok(value) => Ok(value.as_ref()),
                Err(error) => bail!("{error}"),
            },
            _ => Ok(None),
        }
    }
}

fn decode_single<T: Message>(samples: &[Sample]) -> Result<Option<Arc<SampleRecord<T>>>> {
    match samples {
        [] => Ok(None),
        [sample] => Ok(Some(decode_record(&sample.record, &sample.topic)?)),
        _ => bail!("expected a single overlay sample"),
    }
}

pub(super) struct Detector<T> {
    detections: Input,
    display: Display<Arc<SampleRecord<T>>>,
}

impl<T: Message> Detector<T> {
    pub fn new(
        context: &PanelUiContext<'_>,
        name: &str,
        projection: TimeProjection,
    ) -> Result<Self> {
        Ok(Self {
            detections: Input::tracked::<T>(context, name, projection, Selection::Exact)?,
            display: Display::default(),
        })
    }

    pub fn watermark(&self) -> Option<Time> {
        self.detections.watermark()
    }

    pub fn ready(&mut self, time: Time) -> bool {
        self.display.ready(time, [self.detections.request(time)])
    }

    pub fn get(&mut self, time: Time) -> Result<Option<&T>> {
        Ok(self
            .display
            .get(time, || self.detections.single())?
            .map(|record| &record.value))
    }
}

#[cfg(test)]
mod tests {
    use super::{super::tests::raw_sample, *};

    #[test]
    fn decode_errors_remain_visible_and_publication_changes_identity() {
        let sample = raw_sample("/input", 1, 10, 20, &7u64);
        assert!(decode_single::<u32>(std::slice::from_ref(&sample)).is_err());
        let mut changed = sample.clone();
        Arc::make_mut(&mut changed.record).publication = Some(([2; 16], 1));
        assert!(SampleIdentity::from(&sample) != SampleIdentity::from(&changed));
    }

    #[test]
    fn pending_candidates_preserve_the_display_until_their_texture_is_painted() -> Result<()> {
        use Update::*;
        let mut display = Display::default();
        let first = Time::from_nanos(10);
        let next = Time::from_nanos(20);
        assert!(display.ready(first, [Changed]));
        assert_eq!(display.get(first, || Ok(Some(7)))?, Some(&7));

        assert!(!display.ready(next, [Changed, Pending]));
        assert_eq!(display.get(first, || bail!("decoded again"))?, Some(&7));
        assert_eq!(display.get(next, || bail!("decoded pending input"))?, None);

        assert!(display.ready(next, [Unchanged, Changed]));
        assert_eq!(
            display.get(first, || bail!("replaced too early"))?,
            Some(&7)
        );
        assert_eq!(display.get(next, || Ok(None))?, None);
        assert!(display.ready(next, [Unchanged, Unchanged]));
        assert_eq!(
            display.get(next, || bail!("decoded missing data again"))?,
            None
        );
        Ok(())
    }
}
