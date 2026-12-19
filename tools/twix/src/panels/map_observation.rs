use std::sync::Arc;

use color_eyre::{Result, eyre::bail};
use ros_z::Message;
use ros_z::qos::{QosDurability, QosProfile};
use ros_z_debug::{
    ObservationPolicy, SampleRecord, TargetIdentity, TopicReference,
    query::{
        TimeProjection, TypedPlanObservation, decode_record,
        plan::{self, Expr, Frame, InputSpec, Sample, Selection, Source, State, TopicSource},
    },
};
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, LocalizationStatus},
};

use super::sample::{SampleIdentity, same_inputs};
use crate::repaint::{ObservationContext, ObservationRepaint, RepaintOnUpdates};

pub(super) const DIMENSIONS: usize = 0;
pub(super) const STATUS: usize = 1;
pub(super) const ESTIMATE: usize = 2;

pub(super) type FrameIdentity = Frame<SampleIdentity<'static>>;

fn same_frame(old: &FrameIdentity, new: &Frame) -> bool {
    old.primary == SampleIdentity::from(&new.primary)
        && same_inputs(&old.inputs, &new.inputs, |cached, sample| {
            *cached == SampleIdentity::from(sample)
        })
}

fn frame_identity(frame: &Frame) -> FrameIdentity {
    Frame {
        primary: SampleIdentity::from(&frame.primary).into_owned(),
        inputs: frame
            .inputs
            .iter()
            .map(|input| match input {
                State::Pending => State::Pending,
                State::Failed(error) => State::Failed(error.clone()),
                State::Ready(samples) => State::Ready(
                    samples
                        .iter()
                        .map(|sample| SampleIdentity::from(sample).into_owned())
                        .collect(),
                ),
            })
            .collect(),
    }
}

pub(super) struct MapObservation {
    namespace: String,
    generation: u64,
    observation: TypedPlanObservation<Option<Frame>>,
    displayed_frame: State<Option<FrameIdentity>>,
    _repaint: ObservationRepaint,
}

impl MapObservation {
    pub(super) fn new(
        context: &impl ObservationContext,
        plan: Expr<Option<Frame>>,
    ) -> Result<Self> {
        let connection = context.backend().query_connection();
        let _runtime = context.backend().runtime_handle().enter();
        let observation = plan.observe(connection.backend, connection.cursor)?;
        let repaint = observation.raw().repaint_on_updates(context);
        Ok(Self {
            namespace: context.backend().namespace(),
            generation: context.backend().presentation_identity().0,
            observation,
            displayed_frame: State::Pending,
            _repaint: repaint,
        })
    }

    pub(super) fn is_bound(&self, context: &impl ObservationContext) -> bool {
        self.namespace == context.backend().namespace()
            && self.generation == context.backend().presentation_identity().0
    }

    fn snapshot(&self, allow_partial: bool) -> State<Option<Frame>> {
        let snapshot = self.observation.snapshot();
        if !allow_partial && !snapshot.raw.evaluation.settled() {
            return State::Pending;
        }
        snapshot.state
    }

    pub(super) fn update<T: Default>(
        &mut self,
        displayed: &mut T,
        allow_partial: bool,
        decode: impl FnOnce(&Frame) -> Result<T>,
    ) -> Result<bool> {
        let state = self.snapshot(allow_partial);
        commit(&mut self.displayed_frame, displayed, state, decode)
    }
}

pub(super) fn latched_policy() -> ObservationPolicy {
    ObservationPolicy::default().with_subscriber_qos(QosProfile {
        durability: QosDurability::TransientLocal,
        ..Default::default()
    })
}

pub(super) fn base_inputs(
    target: &TargetIdentity,
    payload_time: &TimeProjection,
    pose_selection: Selection,
) -> Result<(Expr<Option<Sample>>, Vec<InputSpec>)> {
    let mut dimensions =
        source::<FieldDimensions>(target, "field_dimensions", TimeProjection::SourceTime)?;
    let mut status =
        source::<LocalizationStatus>(target, "localization/status", payload_time.clone())?;
    dimensions.live_policy = latched_policy();
    status.live_policy = latched_policy();
    let estimate =
        source::<LocalizationEstimate>(target, "localization/estimate", payload_time.clone())?;
    let primary = Source::from(estimate.clone())
        .latest(plan::cursor())
        .or_else(Source::from(dimensions.clone()).latest(plan::cursor()));
    let inputs = vec![
        InputSpec {
            source: dimensions.into(),
            selection: Selection::latest(),
        },
        InputSpec {
            source: status.into(),
            selection: Selection::latest(),
        },
        InputSpec {
            source: estimate.into(),
            selection: pose_selection,
        },
    ];
    Ok((primary, inputs))
}

pub(super) fn source<T: Message>(
    target: &TargetIdentity,
    topic: &str,
    projection: TimeProjection,
) -> Result<TopicSource> {
    let mut source = TopicSource::new(TopicReference::new(topic)?.resolve(target)?, projection);
    source.expected_type = Some(T::type_info());
    Ok(source)
}

pub(super) fn input<T: Message>(frame: &Frame, slot: usize) -> Result<Vec<Arc<SampleRecord<T>>>> {
    match frame.inputs.get(slot) {
        Some(State::Ready(samples)) => samples
            .iter()
            .map(|sample| decode_record(&sample.record, &sample.topic).map_err(Into::into))
            .collect(),
        Some(State::Failed(error)) => bail!("{error}"),
        _ => bail!("map input {slot} has not resolved"),
    }
}

pub(super) fn commit<T: Default>(
    cached: &mut State<Option<FrameIdentity>>,
    displayed: &mut T,
    state: State<Option<Frame>>,
    decode: impl FnOnce(&Frame) -> Result<T>,
) -> Result<bool> {
    match (&*cached, state) {
        (_, State::Pending) | (State::Ready(None), State::Ready(None)) => return Ok(false),
        (_, State::Failed(error)) => bail!("{error}"),
        (State::Ready(Some(old)), State::Ready(Some(new))) if same_frame(old, &new) => {
            return Ok(false);
        }
        (_, State::Ready(Some(frame))) => {
            *displayed = decode(&frame)?;
            *cached = State::Ready(Some(frame_identity(&frame)));
        }
        (_, State::Ready(None)) => {
            *displayed = T::default();
            *cached = State::Ready(None);
        }
    }
    Ok(true)
}
