//! K1 body buttons enter through the same raw transport as real hardware.
use std::time::Duration;

use booster::{ButtonEventMsg, ButtonEventType};
use color_eyre::{Result, eyre::eyre};
use ros_z::time::Time;
use types::primary_state::PrimaryState;

use crate::robotics::Robotics;

pub async fn publish(session: &zenoh::Session, button: i32, event: ButtonEventType) -> Result<()> {
    let bytes =
        cdr::serialize::<_, _, cdr::CdrLe>(&ButtonEventMsg { button, event }, cdr::Infinite)?;
    session
        .put("rt/button_event", bytes)
        .await
        .map_err(|error| eyre!("{error}"))
}

pub(crate) const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

fn release(io: &Robotics, button: i32, long: bool) -> Result<()> {
    if long {
        io.button_event(button, ButtonEventType::LongPressEnd)?;
    }
    io.button_event(button, ButtonEventType::PressUp)?;
    if !long {
        io.button_event(button, ButtonEventType::SingleClick)?;
    }
    Ok(())
}
fn press(io: &Robotics, button: i32, long: bool) -> Result<()> {
    io.button_event(button, ButtonEventType::PressDown)?;
    if long {
        io.button_event(button, ButtonEventType::LongPressStart)?;
        io.button_event(button, ButtonEventType::LongPressHold)?;
    }
    release(io, button, long)
}

/// Boot through the real button handler and safe-pose check. No primary-state override
/// survives startup, so subsequent buttons and Game Controller packets own the state.
#[derive(Default)]
pub struct Startup {
    started: Option<Time>,
    last_press: Option<Time>,
    waiting_for_damping: bool,
}
impl Startup {
    pub fn reset(io: &Robotics) -> Result<Self, String> {
        press(io, 0, false).map_err(|error| format!("Reset button: {error:#}"))?;
        Ok(Self {
            waiting_for_damping: true,
            ..Self::default()
        })
    }

    pub fn advance(&mut self, io: &Robotics) -> Result<bool, String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::PathBuf, sync::Arc};
    use types::buttons::{ButtonPressType, Buttons};

    #[tokio::test(flavor = "multi_thread")]
    async fn raw_body_events_reach_the_real_handler_and_primary_state_filter() {
        let context = Arc::new(
            crate::robotics::transport(None)
                .unwrap()
                .with_namespace("/button_test")
                .with_parameter_layers([
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../etc/parameters/base")
                ])
                .build()
                .await
                .unwrap(),
        );
        let node = context.create_node("test").build().await.unwrap();
        let buttons = node
            .subscriber::<Buttons<Option<ButtonPressType>>>("buttons")
            .build()
            .await
            .unwrap();
        let primary = node
            .subscriber::<PrimaryState>("primary_state")
            .build()
            .await
            .unwrap();
        let safe = node
            .publisher::<bool>("is_safe_pose")
            .build()
            .await
            .unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(button_event_bridge::run_boxed(
            context.clone(),
            context.session().clone(),
        ));
        tasks.spawn(button_event_handler::run_boxed(context.clone()));
        let (_control, sdk) = crate::simulated_sdk::subscribe(context.session())
            .await
            .unwrap();
        tasks.spawn(sdk);
        tasks.spawn(primary_state_filter::run_boxed(
            context.clone(),
            context.session().clone(),
        ));
        tokio::time::timeout(Duration::from_secs(10), async {
            assert_eq!(primary.recv().await.unwrap(), PrimaryState::Damping);
            // Acknowledge discovery through the real bridge/handler, then start assertions.
            loop {
                safe.publish(context.clock().now(), &true).await.unwrap();
                publish(context.session(), 0, ButtonEventType::PressDown)
                    .await
                    .unwrap();
                if tokio::time::timeout(Duration::from_millis(50), buttons.recv())
                    .await
                    .is_ok()
                {
                    break;
                }
            }
            // Prove PressDown alone does not change primary state; this also acknowledges
            // the safe-pose cache before sending Stand.
            loop {
                safe.publish(context.clock().now(), &true).await.unwrap();
                publish(context.session(), 0, ButtonEventType::PressDown)
                    .await
                    .unwrap();
                if let Ok(Ok(state)) =
                    tokio::time::timeout(Duration::from_millis(50), primary.recv()).await
                {
                    assert_eq!(state, PrimaryState::Damping);
                    break;
                }
            }
            for (button, long, expected) in [
                (1, false, PrimaryState::Prepare),
                (1, true, PrimaryState::Initial),
                (2, true, PrimaryState::Playing),
                (0, false, PrimaryState::Damping),
            ] {
                publish(context.session(), button, ButtonEventType::PressDown)
                    .await
                    .unwrap();
                if long {
                    publish(context.session(), button, ButtonEventType::LongPressStart)
                        .await
                        .unwrap();
                    publish(context.session(), button, ButtonEventType::LongPressHold)
                        .await
                        .unwrap();
                    publish(context.session(), button, ButtonEventType::LongPressEnd)
                        .await
                        .unwrap();
                }
                publish(context.session(), button, ButtonEventType::PressUp)
                    .await
                    .unwrap();
                loop {
                    let event = buttons.recv().await.unwrap();
                    if let Some(press) = event[button] {
                        assert!(matches!(
                            (press, long),
                            (ButtonPressType::Long, true) | (ButtonPressType::Short, false)
                        ));
                        break;
                    }
                }
                loop {
                    if primary.recv().await.unwrap() == expected {
                        break;
                    }
                }
            }
        })
        .await
        .unwrap();
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        context.shutdown().unwrap();
    }
}
