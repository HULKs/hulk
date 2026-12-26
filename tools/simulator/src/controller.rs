//! One physical gamepad, routed to the selected robot with a fresh Start edge.
use crate::team::RobotId;
use color_eyre::Result;
use ros_z::prelude::*;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use types::controller_input::{Button, ControllerInput};

pub(crate) struct Controller {
    selected: Arc<Mutex<Option<RobotId>>>,
    additions: tokio::sync::mpsc::UnboundedSender<RobotId>,
    task: tokio_util::task::AbortOnDropHandle<Result<()>>,
    source: Arc<Context>,
    outbound: Context,
    reader: tokio_util::task::AbortOnDropHandle<Result<()>>,
}
struct Target {
    node: Node,
    publisher: Publisher<ControllerInput>,
    behavior: ros_z::cache::Cache<behavior_node::node::Blackboard>,
    suppress_start: bool,
}
impl Target {
    async fn connect(context: &Context, id: RobotId) -> Result<Self> {
        let node = context
            .create_node("simulator_gamepad")
            .with_namespace(crate::team::robot_namespace(id))
            .build()
            .await?;
        let publisher = node.publisher("inputs/controller_input").build().await?;
        let behavior = node
            .subscriber("behavior/blackboard")
            .cache(1)
            .build()
            .await?;
        Ok(Self {
            node,
            publisher,
            behavior,
            suppress_start: false,
        })
    }

    async fn send(&mut self, mut input: ControllerInput, fresh_start: bool) -> Result<()> {
        if !input.is_pressed(Button::Start) {
            self.suppress_start = false;
        } else if fresh_start {
            // Reconnect without toggling remote control off on an already enabled robot.
            self.suppress_start = self
                .behavior
                .get_latest()
                .is_some_and(|state| state.remote_control_enabled);
        }
        if self.suppress_start {
            input.buttons.retain(|button| button.name != Button::Start);
        }
        self.publisher
            .publish(self.node.clock().now(), &input)
            .await?;
        Ok(())
    }
}

impl Controller {
    pub async fn new<F: Future<Output = Result<()>> + Send + 'static>(
        router: Option<&str>,
        robots: impl IntoIterator<Item = RobotId>,
        capture: impl FnOnce(Arc<Context>) -> F,
    ) -> Result<Self> {
        // Only routed inputs leave the private capture session. Behavior checks
        // freshness against wall time, even while the simulation is paused.
        let outbound = crate::robotics::transport(router)?
            .with_namespace("/")
            .build()
            .await?;
        let builder = crate::robotics::transport(None)?.with_namespace("/_gamepad");
        let source = Arc::new(builder.build().await?);
        let node = source.create_node("gamepad_router").build().await?;
        let input = node
            .subscriber::<ControllerInput>("inputs/controller_input")
            .cache(1)
            .build()
            .await?;
        let reader =
            tokio_util::task::AbortOnDropHandle::new(tokio::spawn(capture(source.clone())));
        let selected = Arc::new(Mutex::new(Some(RobotId::FIRST)));
        let selection = selected.clone();
        let (additions, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        for id in robots {
            additions.send(id)?;
        }
        let context = outbound.clone();
        let task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            let mut targets = BTreeMap::new();
            let mut gate = Gate::default();
            let mut timer = tokio::time::interval(Duration::from_millis(20));
            loop {
                tokio::select! {
                    id = receiver.recv() => {
                        let Some(id) = id else { break; };
                        targets.insert(id, Target::connect(&context, id).await?);
                        continue;
                    }
                    _ = timer.tick() => {}
                }
                let cutoff = context.clock().now() - Duration::from_millis(250);
                let input = input
                    .get_after(cutoff)
                    .map(|v| v.as_ref().clone())
                    .unwrap_or_default();
                let previous = gate.target();
                let fresh_start = gate.update(*selection.lock().unwrap(), &input);
                let current = gate.target();
                // Send a single disconnect on handover. An idle gamepad must never
                // overwrite commands from a different controller.
                if previous != current
                    && let Some(target) = previous.and_then(|id| targets.get_mut(&id))
                {
                    target.send(ControllerInput::default(), false).await?;
                }
                if let Some(target) = current.and_then(|id| targets.get_mut(&id)) {
                    target.send(input, fresh_start).await?;
                }
            }
            Ok(())
        }));
        Ok(Self {
            selected,
            additions,
            task,
            source,
            outbound,
            reader,
        })
    }
    pub fn poll(slot: &Mutex<Option<Self>>, runtime: &tokio::runtime::Handle) -> Option<String> {
        // Release the lock before joining or closing either session.
        let mut controller = slot
            .lock()
            .unwrap()
            .take_if(|c| c.task.is_finished() || c.reader.is_finished())?;
        let routing = controller.task.is_finished();
        let (name, result) = if routing {
            ("routing", runtime.block_on(&mut controller.task))
        } else {
            // controller_handler logs a warning and returns Ok when Gilrs is unavailable.
            ("capture", runtime.block_on(&mut controller.reader))
        };
        match result {
            Ok(Ok(())) if routing => Some("Local gamepad routing stopped".into()),
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(format!("Local gamepad {name} failed: {error:#}")),
            Err(error) => Some(format!("Local gamepad {name} task failed: {error}")),
        }
    }
    pub fn select(&self, id: Option<RobotId>) {
        *self.selected.lock().unwrap() = id;
    }
    pub fn add(&self, id: RobotId) {
        let _ = self.additions.send(id);
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.task.abort();
        self.reader.abort();
        let _ = self.source.shutdown();
        let _ = self.outbound.shutdown();
    }
}
#[derive(Default)]
struct Gate {
    selected: Option<RobotId>,
    armed: bool,
    last_start: bool,
}
impl Gate {
    fn target(&self) -> Option<RobotId> {
        self.selected.filter(|_| self.armed)
    }

    fn update(&mut self, selected: Option<RobotId>, input: &ControllerInput) -> bool {
        // Reconnecting with Start held must not give the gamepad control.
        if !input.connected {
            *self = Self::default();
            return false;
        }
        let start = input.is_pressed(Button::Start);
        if selected != self.selected {
            self.selected = selected;
            self.armed = false;
            self.last_start = start;
        }
        let start_edge = start && !self.last_start;
        self.last_start = start;
        let fresh = start_edge && !self.armed;
        if fresh {
            self.armed = true;
        }
        fresh
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::TeamId;
    use types::controller_input::ControllerButton;

    const OPPONENT: RobotId = RobotId {
        team: TeamId::Opponents,
        number: 1,
    };

    #[test]
    fn unavailable_capture_is_removed_once_and_real_failures_are_reported() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        for failed in [false, true] {
            let capture = move |_| async move {
                color_eyre::eyre::ensure!(!failed, "reader failure");
                Ok(())
            };
            let controller = runtime
                .block_on(Controller::new(None, [], capture))
                .unwrap();
            assert_ne!(
                controller.source.session().zid(),
                controller.outbound.session().zid()
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !controller.reader.is_finished() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            let slot = Mutex::new(Some(controller));
            let error = Controller::poll(&slot, runtime.handle());
            assert_eq!(
                error.as_deref(),
                failed.then_some("Local gamepad capture failed: reader failure")
            );
            assert!(slot.lock().unwrap().is_none());
            assert_eq!(Controller::poll(&slot, runtime.handle()), None);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn targets_share_a_session_but_keep_their_own_namespace() -> Result<()> {
        let context = ContextBuilder::isolated_for_test().build().await?;
        let observer = context.create_node("observer").build().await?;
        let own = observer
            .subscriber::<ControllerInput>("/hulks/1/inputs/controller_input")
            .build()
            .await?;
        let other = observer
            .subscriber::<ControllerInput>("/opponents/1/inputs/controller_input")
            .build()
            .await?;
        let mut player = Target::connect(&context, RobotId::FIRST).await?;
        let mut opponent = Target::connect(&context, OPPONENT).await?;
        let input = ControllerInput {
            connected: true,
            ..Default::default()
        };
        let before = context.clock().now();
        player.send(input.clone(), false).await?;
        drop(player);
        opponent.send(ControllerInput::default(), false).await?;
        let received =
            tokio::time::timeout(Duration::from_secs(2), own.recv_with_metadata()).await??;
        assert_eq!(received.message, input);
        assert!(received.source_time >= before);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), other.recv()).await??,
            ControllerInput::default()
        );
        context.shutdown()?;
        Ok(())
    }

    #[test]
    fn switching_requires_start_release_and_a_new_press() {
        let released = ControllerInput {
            connected: true,
            ..Default::default()
        };
        let pressed = ControllerInput {
            buttons: vec![ControllerButton {
                name: Button::Start,
                pressed: true,
                value: 1.0,
            }],
            ..released.clone()
        };
        let mut gate = Gate::default();
        for id in [
            RobotId::FIRST,
            OPPONENT,
            RobotId::FIRST,
            RobotId {
                number: 2,
                ..RobotId::FIRST
            },
        ] {
            assert!(!gate.update(Some(id), &pressed));
            assert_eq!(gate.target(), None);
            assert!(!gate.update(Some(id), &released));
            assert!(gate.update(Some(id), &pressed));
            assert_eq!(gate.target(), Some(id));
        }
        let selected = gate.target();
        assert!(!gate.update(selected, &ControllerInput::default()));
        assert!(!gate.update(selected, &pressed));
        assert_eq!(gate.target(), None);
        assert!(!gate.update(selected, &released));
        assert!(gate.update(selected, &pressed));
        assert_eq!(gate.target(), selected);
    }
}
