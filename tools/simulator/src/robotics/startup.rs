use super::HulkDriver;
use crate::{bevy_mujoco::SharedPhysics, buttons::press, robot_io::RobotBinding, scene::robot};
use bevy::prelude::*;
use ros_z::time::Time;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use types::primary_state::PrimaryState;

// Reserve control time before the shared timeline so a new robot can initialize
// without advancing an existing match or rewinding its own timers at handover.
// Before joint control is acquired, each logical step is followed by at least
// the same wall delay. This reserve covers the whole acquisition deadline.
const STARTUP_STEP: Duration = Duration::from_millis(2);
const BEHAVIOR_PERIOD: Duration = Duration::from_millis(20);
pub(super) const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Run the real Damping -> Prepare -> Initial control path against a held pose,
/// then catch up to the shared clock before adding this robot to the scene.
pub(super) fn bootstrap(
    io: &HulkDriver,
    paths: &crate::Paths,
    pose: Transform,
    clock: &ros_z::time::Clock,
    cancelled: &AtomicBool,
) -> color_eyre::Result<()> {
    thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut app = App::new();
                app.add_plugins((MinimalPlugins, crate::bevy_mujoco::MujocoWorldPlugin));
                let entity = app
                    .world_mut()
                    .spawn((robot::mjcf_object(paths), Transform::default()))
                    .id();
                app.update();
                let physics = app.world().resource::<SharedPhysics>().clone();
                if let Some(error) = physics.take_edit_error() {
                    return Err(color_eyre::eyre::eyre!(error));
                }
                let observation = {
                    let mut world = physics.lock();
                    let binding =
                        RobotBinding::new(world.data(), &format!("object_{}_", entity.to_bits()))?;
                    binding.reset_joints(world.data_mut());
                    // Match the exact initial orientation to avoid an IMU jump at handover.
                    world
                        .ground_object(entity, pose)
                        .map_err(|error| color_eyre::eyre::eyre!(error))?;
                    let mut observation = binding.observe(world.data());
                    observation.stationary();
                    observation
                };
                let mut startup = Startup::default();
                // This observer is only needed during warm-up. A completed
                // command cycle acknowledges each clock step before catch-up.
                let commands = io.startup_commands()?;
                let mut last_sample = None;
                let deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    color_eyre::eyre::ensure!(
                        !cancelled.load(Ordering::Acquire),
                        "Robot startup cancelled"
                    );
                    color_eyre::eyre::ensure!(
                        Instant::now() < deadline,
                        "Robot startup timed out: {}",
                        io.status()
                    );
                    if let Some(error) = io.poll() {
                        return Err(color_eyre::eyre::eyre!(error));
                    }
                    let current = io.now();
                    // Do not flood the node queues with identical samples while
                    // waiting for an actuator command at a frozen timestamp.
                    if last_sample != Some(current) {
                        io.publish_observation(&observation, current)?;
                        last_sample = Some(current);
                    }
                    let initialized = io.inference.get_latest().is_some_and(|status| {
                        matches!(status.state, motion_inference::node::State::Initialized)
                    });
                    let complete = initialized
                        && startup
                            .advance(io)
                            .map_err(|error| color_eyre::eyre::eyre!(error))?;
                    // Motion can keep emitting fresh actuator packets from an old
                    // behavior command. Give both loops time to catch up before
                    // advancing the private clock by another policy cycle.
                    let behavior_current = io
                        .last_motion_command_time()
                        .is_some_and(|stamp| current.duration_since(stamp) <= BEHAVIOR_PERIOD);
                    let command_current = behavior_current
                        && commands
                            .latest_stamp()
                            .is_some_and(|stamp| stamp >= current);
                    let target = clock.now();
                    if complete && command_current && current == target {
                        break;
                    }
                    if initialized && current < target && (!complete || command_current) {
                        // After handover, catch up in policy-sized steps, keeping
                        // sensor and command ages below their production limits.
                        let period = if complete {
                            BEHAVIOR_PERIOD
                        } else {
                            STARTUP_STEP
                        };
                        io.advance_time(period.min(target.duration_since(current)))?;
                    }
                    thread::sleep(if complete {
                        Duration::from_millis(1)
                    } else {
                        STARTUP_STEP
                    });
                }
                Ok(())
            })
            .join()
            .map_err(|_| color_eyre::eyre::eyre!("Robot initialization panicked"))?
    })
}

/// Boot through the real button handler and safe-pose check. No primary-state override
/// survives startup, so subsequent buttons and Game Controller packets own the state.
#[derive(Default)]
pub(super) struct Startup {
    started: Option<Time>,
    last_press: Option<Time>,
    waiting_for_damping: bool,
}
impl Startup {
    pub fn reset(io: &HulkDriver) -> Result<Self, String> {
        press(io, 0, false).map_err(|error| format!("Reset button: {error:#}"))?;
        Ok(Self {
            waiting_for_damping: true,
            ..Self::default()
        })
    }

    pub fn advance(&mut self, io: &HulkDriver) -> Result<bool, String> {
        let now = io.now();
        let started = *self.started.get_or_insert(now);
        let primary = io.primary.get_latest().map(|state| *state);
        let active = primary
            .is_some_and(|state| !matches!(state, PrimaryState::Damping | PrimaryState::Prepare));
        // Team bootstrap polls again while catching up to the match clock.
        // Once the legs are under control, only the overall bootstrap deadline applies.
        if !self.waiting_for_damping && active && io.actuator_control().supports_standing() {
            return Ok(true);
        }
        if now.duration_since(started) >= STARTUP_TIMEOUT {
            return Err(format!(
                "Startup could not acquire joint control: primary={primary:?}, sdk_mode={:?}, safe_pose={:?}",
                io.actuator_control().mode,
                io.safe_pose.get_latest()
            ));
        }
        let Some(safe) = io.safe_pose.get_latest() else {
            return Ok(false);
        };
        if self
            .last_press
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(250))
        {
            return Ok(false);
        }
        let long = match primary {
            Some(PrimaryState::Damping)
                if io.actuator_control().mode == booster::RobotMode::Damping =>
            {
                self.waiting_for_damping = false;
                false
            }
            Some(PrimaryState::Prepare)
                if !self.waiting_for_damping
                    && *safe
                    && io.actuator_control().mode == booster::RobotMode::Prepare
                    && io.posture.get_latest().is_some_and(|posture| {
                        posture.is_valid(now)
                            && posture.posture == types::fall_detection::Posture::Upright
                    }) =>
            {
                true
            }
            _ => return Ok(false),
        };
        press(io, 1, long).map_err(|error| format!("Startup button: {error:#}"))?;
        self.last_press = Some(now);
        Ok(false)
    }
}
