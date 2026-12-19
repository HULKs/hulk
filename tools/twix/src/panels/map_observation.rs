use std::sync::Arc;

use color_eyre::{Result, eyre::bail};
use ros_z::{
    Message,
    qos::{QosDurability, QosProfile},
};
use ros_z_debug::{
    ObservationPolicy, SampleRecord,
    query::{
        PlanObservation, TimeEncoding, TimeProjection, decode_record,
        plan::{self, Expr, Frame, InputSpec, Sample, Selection, State, Value},
    },
};
use types::{
    field_dimensions::FieldDimensions,
    localization::{LocalizationEstimate, LocalizationStatus},
};

use super::sample::{InputIdentity, SampleIdentity, source};
use crate::repaint::{ObservationContext, ObservationRepaint, RepaintOnUpdates};

pub(super) const DIMENSIONS: usize = 0;
pub(super) const STATUS: usize = 1;
pub(super) const ESTIMATE: usize = 2;

#[derive(Default)]
pub(super) enum DisplayedFrame {
    #[default]
    Uninitialized,
    Empty,
    Frame {
        primary: SampleIdentity,
        inputs: InputIdentity,
    },
}

impl DisplayedFrame {
    pub(super) fn update<T: Default>(
        &mut self,
        state: &State<Value>,
        decode: impl FnOnce(&Frame) -> Result<T>,
    ) -> Result<Option<T>> {
        let frames = match state {
            State::Pending => return Ok(None),
            State::Failed(error) => bail!("{error}"),
            State::Ready(Value::Frames(frames)) => frames,
            State::Ready(_) => bail!("expected a map frame"),
        };
        match frames.as_slice() {
            [] if matches!(self, Self::Empty) => Ok(None),
            [] => {
                *self = Self::Empty;
                Ok(Some(T::default()))
            }
            [frame] => {
                if let Self::Frame { primary, inputs } = self
                    && primary.matches(&frame.primary)
                    && inputs.matches(&frame.inputs)
                {
                    return Ok(None);
                }
                let data = decode(frame)?;
                *self = Self::Frame {
                    primary: (&frame.primary).into(),
                    inputs: InputIdentity::new(&frame.inputs),
                };
                Ok(Some(data))
            }
            _ => bail!("expected at most one map frame"),
        }
    }
}

pub(super) struct MapObservation {
    namespace: String,
    generation: u64,
    observation: PlanObservation,
    displayed_frame: DisplayedFrame,
    _repaint: ObservationRepaint,
}

impl MapObservation {
    pub(super) fn new(
        context: &impl ObservationContext,
        plan: Expr<Option<Frame>>,
    ) -> Result<Self> {
        let connection = context.backend().query_connection();
        let _runtime = context.backend().runtime_handle().enter();
        let namespace = context.backend().namespace();
        let mut plan = plan.plan();
        plan.resolve_topics(&namespace)?;
        let observation = connection.backend.observe(connection.cursor, plan)?;
        let repaint = observation.repaint_on_updates(context);
        Ok(Self {
            namespace,
            generation: context.backend().presentation_identity().0,
            observation,
            displayed_frame: DisplayedFrame::default(),
            _repaint: repaint,
        })
    }

    pub(super) fn is_bound(&self, context: &impl ObservationContext) -> bool {
        self.namespace == context.backend().namespace()
            && self.generation == context.backend().presentation_identity().0
    }

    pub(super) fn update<T: Default>(
        &mut self,
        allow_partial: bool,
        decode: impl FnOnce(&Frame) -> Result<T>,
    ) -> Result<Option<T>> {
        let status = self.observation.status();
        let evaluation = &status.snapshot.evaluation;
        if !status.current || (!allow_partial && !evaluation.settled()) {
            return Ok(None);
        }
        self.displayed_frame.update(&evaluation.state, decode)
    }
}

pub(super) fn latched_policy() -> ObservationPolicy {
    ObservationPolicy::default().with_subscriber_qos(QosProfile {
        durability: QosDurability::TransientLocal,
        ..Default::default()
    })
}

pub(super) fn localization_inputs(pose_selection: Selection) -> Result<[InputSpec; 3]> {
    let payload_time = TimeProjection::field(".time", TimeEncoding::RosZTime)?;
    let mut dimensions = source::<FieldDimensions>("field_dimensions", TimeProjection::SourceTime);
    let mut status = source::<LocalizationStatus>("localization/status", payload_time.clone());
    dimensions.live_policy = latched_policy();
    status.live_policy = latched_policy();
    let estimate = source::<LocalizationEstimate>("localization/estimate", payload_time);
    Ok([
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
    ])
}

pub(super) fn base_inputs(
    pose_selection: Selection,
) -> Result<(Expr<Option<Sample>>, Vec<InputSpec>)> {
    let inputs = localization_inputs(pose_selection)?;
    let primary = inputs[ESTIMATE]
        .source
        .latest(plan::cursor())
        .or_else(inputs[DIMENSIONS].source.latest(plan::cursor()));
    Ok((primary, inputs.into()))
}

pub(super) fn samples(frame: &Frame, slot: usize) -> Result<&[Sample]> {
    match frame.inputs.get(slot) {
        Some(State::Ready(samples)) => Ok(samples),
        Some(State::Failed(error)) => bail!("{error}"),
        _ => bail!("map input {slot} has not resolved"),
    }
}

pub(super) fn input<T: Message>(
    frame: &Frame,
    slot: usize,
) -> Result<Option<Arc<SampleRecord<T>>>> {
    match samples(frame, slot)? {
        [] => Ok(None),
        [sample] => Ok(Some(decode_record(&sample.record, &sample.topic)?)),
        _ => bail!("expected at most one sample for map input {slot}"),
    }
}
