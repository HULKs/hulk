use std::{collections::BTreeMap, sync::Arc, time::Duration};

use ros_z::{
    dynamic::{DynamicPayload, DynamicValue, SelectedValue, ValuePath},
    time::Time,
};
use ros_z_debug::{
    SampleRecord,
    query::{self, DynamicObservation},
};

use crate::repaint::{ObservationContext, ObservationRepaint, RepaintOnUpdates};

type Records = Arc<[Arc<SampleRecord<DynamicPayload>>]>;

/// One time-window observation per distinct topic in this panel. Field selections
/// share its decoded history, including samples received between UI frames.
#[derive(Default)]
pub(super) struct PlotHistory {
    topics: BTreeMap<String, Result<TopicHistory, String>>,
    namespace: String,
    identity: (u64, u64),
    duration: Duration,
}

struct TopicHistory {
    observation: DynamicObservation,
    _repaint: ObservationRepaint,
    records: Records,
    error: Option<String>,
}

impl PlotHistory {
    /// Reconcile subscriptions with the configured sources. Returns true when
    /// the target, cursor revision or retention changed.
    pub fn reconcile<'a>(
        &mut self,
        context: &impl ObservationContext,
        topics: impl Iterator<Item = &'a str>,
        duration: Duration,
    ) -> bool {
        let namespace = context.backend().namespace();
        let identity = context.backend().presentation_identity();
        let previous = std::mem::replace(&mut self.identity, identity);
        let rebind =
            self.namespace != namespace || self.duration != duration || previous.0 != identity.0;
        let seek = previous.1 != identity.1;
        if rebind {
            self.topics.clear();
            self.namespace = namespace;
            self.duration = duration;
        } else if seek {
            for history in self.topics.values_mut().flatten() {
                history.records = Arc::from([]);
                history.error = None;
            }
        }
        let topics: std::collections::BTreeSet<_> =
            topics.filter(|topic| !topic.is_empty()).collect();
        self.topics
            .retain(|topic, _| topics.contains(topic.as_str()));
        for topic in topics {
            self.topics.entry(topic.to_owned()).or_insert_with(|| {
                TopicHistory::new(context, topic, duration).map_err(|error| error.to_string())
            });
        }
        rebind || seek
    }

    pub fn refresh(&mut self) {
        for history in self.topics.values_mut().flatten() {
            match history.observation.snapshot() {
                Ok(records) => {
                    history.records = records;
                    history.error = None;
                }
                Err(error) => history.error = Some(error.to_string()),
            }
        }
    }

    /// Newest sample of the displayed snapshot, which stays fixed while paused.
    pub fn latest(&self, topic: &str) -> Option<Arc<SampleRecord<DynamicPayload>>> {
        self.topics
            .get(topic)?
            .as_ref()
            .ok()?
            .records
            .last()
            .cloned()
    }

    pub fn end_time(&self) -> Option<Time> {
        self.topics
            .values()
            .filter_map(|entry| {
                entry
                    .as_ref()
                    .ok()?
                    .records
                    .last()
                    .map(|sample| sample.effective_time)
            })
            .max()
    }

    pub fn status(&self, topic: &str) -> (String, bool) {
        match self.topics.get(topic) {
            Some(Ok(history)) => {
                let mut status = if history.records.is_empty() {
                    "waiting for samples".into()
                } else {
                    format!("{} samples", history.records.len())
                };
                let diagnostics = history.observation.diagnostics();
                for message in history.error.iter().chain(diagnostics) {
                    status.push('\n');
                    status.push_str(message);
                }
                (status, history.error.is_some() || !diagnostics.is_empty())
            }
            Some(Err(error)) => (error.clone(), true),
            None => ("Enter a topic and select a numeric field.".into(), false),
        }
    }

    pub fn project(&self, topic: &str, path: &str, series: &mut SeriesData) {
        let history = self.topics.get(topic).and_then(|entry| entry.as_ref().ok());
        series.refresh(history, path);
    }
}

impl TopicHistory {
    fn new(
        context: &impl ObservationContext,
        topic: &str,
        duration: Duration,
    ) -> ros_z_debug::Result<Self> {
        let backend = context.backend();
        let _runtime = backend.runtime_handle().enter();
        let observation = query::dynamic(topic)
            .window(duration)
            .observe(&backend.query_connection(), &backend.namespace())?;
        let repaint = observation.raw().repaint_on_updates(context);
        Ok(Self {
            observation,
            _repaint: repaint,
            records: Arc::from([]),
            error: None,
        })
    }
}

/// Numeric projection of one retained snapshot. Missing and non-finite values
/// separate segments so the renderer cannot draw across unavailable data.
#[derive(Default)]
pub(super) struct SeriesData {
    records: Option<Records>,
    path: String,
    pub segments: Vec<Vec<(Time, f64)>>,
    pub issue: Option<String>,
    pub gaps: usize,
}

impl SeriesData {
    fn refresh(&mut self, history: Option<&TopicHistory>, path: &str) {
        let records = history.map(|history| &history.records);
        if self.path == path
            && match (&self.records, records) {
                (Some(old), Some(new)) => Arc::ptr_eq(old, new),
                (None, None) => true,
                _ => false,
            }
        {
            return;
        }
        self.records = records.cloned();
        self.path = path.to_owned();
        self.segments.clear();
        self.issue = None;
        self.gaps = 0;
        let path = match path.parse::<ValuePath>() {
            Ok(path) => path,
            Err(error) => {
                self.issue = Some(error.to_string());
                return;
            }
        };
        if let Some(history) = history {
            self.project_samples(
                &path,
                history
                    .records
                    .iter()
                    .map(|record| (record.effective_time, &record.value)),
                history.observation.skipped_times(),
            );
        }
    }

    fn project_samples<'a>(
        &mut self,
        path: &ValuePath,
        samples: impl Iterator<Item = (Time, &'a DynamicPayload)>,
        skipped_times: &[Time],
    ) {
        let mut skipped = skipped_times.iter().copied().peekable();
        let mut segment = Vec::new();
        for (time, payload) in samples {
            while skipped.next_if(|stamp| *stamp <= time).is_some() {
                self.gaps += 1;
                if !segment.is_empty() {
                    self.segments.push(std::mem::take(&mut segment));
                }
            }
            let value = path
                .select(payload)
                .map_err(|error| error.to_string())
                .and_then(numeric_value);
            match value {
                Ok(value) => {
                    self.issue = None;
                    segment.push((time, value));
                }
                Err(error) => {
                    self.issue = Some(error);
                    self.gaps += 1;
                    if !segment.is_empty() {
                        self.segments.push(std::mem::take(&mut segment));
                    }
                }
            }
        }
        self.gaps += skipped.count();
        if !segment.is_empty() {
            self.segments.push(segment);
        }
    }
}

fn numeric_value(selected: SelectedValue<'_>) -> Result<f64, String> {
    let value = match selected {
        SelectedValue::Byte(value) => f64::from(value),
        SelectedValue::Value(value) => match value {
            DynamicValue::Int8(value) => f64::from(*value),
            DynamicValue::Int16(value) => f64::from(*value),
            DynamicValue::Int32(value) => f64::from(*value),
            DynamicValue::Int64(value) => *value as f64,
            DynamicValue::Uint8(value) => f64::from(*value),
            DynamicValue::Uint16(value) => f64::from(*value),
            DynamicValue::Uint32(value) => f64::from(*value),
            DynamicValue::Uint64(value) => *value as f64,
            DynamicValue::Float32(value) => f64::from(*value),
            DynamicValue::Float64(value) => *value,
            DynamicValue::Optional(Some(value)) => {
                return numeric_value(SelectedValue::Value(value));
            }
            DynamicValue::Optional(None) => {
                return Err("Value unavailable: optional is absent.".into());
            }
            _ => return Err("Select a numeric field to plot.".into()),
        },
        SelectedValue::EnumPayload(_) => return Err("Select a numeric field to plot.".into()),
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err("Value is NaN or infinite.".into())
    }
}

pub(super) fn seconds_from(time: Time, origin: Time) -> f64 {
    // Subtract before converting to preserve sub-millisecond resolution at
    // wallclock-sized timestamps.
    (time.as_nanos() - origin.as_nanos()) as f64 / 1e9
}

#[cfg(test)]
mod tests {
    use super::*;
    use ros_z::Message;

    #[test]
    fn skipped_record_breaks_line_between_valid_samples() {
        let payload =
            DynamicPayload::new(Arc::new(i32::schema()), DynamicValue::Int32(42)).unwrap();
        let mut series = SeriesData::default();
        series.project_samples(
            &"".parse().unwrap(),
            [1, 3].into_iter().map(|n| (Time::from_nanos(n), &payload)),
            &[Time::from_nanos(2)],
        );
        assert_eq!(series.gaps, 1);
        assert_eq!(
            series.segments,
            [
                vec![(Time::from_nanos(1), 42.0)],
                vec![(Time::from_nanos(3), 42.0)]
            ]
        );
    }
}
