use std::{boxed::Box, future::Future, pin::Pin};
use std::{collections::HashSet, sync::Arc, time::Duration};

use booster::RobotMode;
use color_eyre::Result;
use serde::{Deserialize, Serialize};

use hardware_interface::LocoClient;
use hsl_network_messages::{GamePhase, PlayerNumber};
use ros_z::{prelude::*, qos::QosDurability};
use tracing::{info, warn};
use types::{
    buttons::{ButtonPressType, Buttons},
    controller_input::{Button, ControllerInput},
    filtered_game_controller_state::FilteredGameControllerState,
    filtered_game_state::FilteredGameState,
    primary_state::PrimaryState,
};

#[derive(Debug, Clone, Serialize, Deserialize, Message)]
#[serde(deny_unknown_fields)]
pub struct Parameters {
    pub injected_primary_state: Option<PrimaryState>,
    pub recorded_primary_states: HashSet<PrimaryState>,
}

pub fn run_boxed(
    ctx: Arc<Context>,
    booster_session: zenoh::Session,
) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
    Box::pin(run(ctx, booster_session))
}

async fn run(ctx: Arc<Context>, booster_session: zenoh::Session) -> Result<()> {
    let node = ctx.create_node("primary_state_filter").build().await?;

    let mut primary_state_filter = PrimaryStateFilter {
        primary_state: read_initial_state(&booster_session).await?,
    };

    let parameters = node.bind_parameter_as::<Parameters>("primary_state_filter")?;
    let player_number_cache = node
        .subscriber::<PlayerNumber>("player_number")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .cache(1)
        .build()
        .await?;

    let filtered_game_controller_state_sub = node
        .subscriber::<FilteredGameControllerState>("filtered_game_controller_state")
        .build()
        .await?;
    let buttons_sub = node
        .subscriber::<Buttons<Option<ButtonPressType>>>("buttons")
        .build()
        .await?;
    let emergency_stop_sub = node
        .subscriber::<()>("motion/emergency_stop")
        .build()
        .await?;
    let is_safe_pose_cache = node
        .subscriber::<bool>("is_safe_pose")
        .cache(1)
        .build()
        .await?;
    let controller_input_sub = node
        .subscriber::<ControllerInput>("inputs/controller_input")
        .build()
        .await?;

    let primary_state_pub = node
        .publisher::<PrimaryState>("primary_state")
        .qos(QosProfile {
            durability: QosDurability::TransientLocal,
            ..Default::default()
        })
        .build()
        .await?;

    primary_state_pub
        .publish(node.clock().now(), &primary_state_filter.primary_state)
        .await?;

    loop {
        let parameters_snapshot = parameters.snapshot();
        let parameters = parameters_snapshot.typed();
        tokio::select! {
            _ = emergency_stop_sub.recv() => {
                warn!("received emergency stop signal, entering damping...");
                primary_state_filter.primary_state = PrimaryState::Damping;
            }
            received_filtered_game_controller_state = filtered_game_controller_state_sub.recv() => {
                let Some(player_number) = player_number_cache.get_latest() else {continue};

                let filtered_game_controller_state = received_filtered_game_controller_state?;

                let previous_primary_state = primary_state_filter.primary_state;
                primary_state_filter.update_with_filtered_game_controller_state(
                    &filtered_game_controller_state,
                    *player_number,
                );
                if primary_state_filter.primary_state != previous_primary_state {
                    info!(
                        target: "primary_state_filter::input",
                        previous_primary_state = ?previous_primary_state,
                        primary_state = ?primary_state_filter.primary_state,
                        game_state = ?filtered_game_controller_state.game_state,
                        player_number = ?*player_number,
                        penalty = ?filtered_game_controller_state.penalties[*player_number],
                        "primary state changed from game controller"
                    );
                }
            }
            received_buttons = buttons_sub.recv() => {
                let Some(is_safe_pose) = is_safe_pose_cache.get_latest() else {continue};

                let buttons = received_buttons?;

                let previous_primary_state = primary_state_filter.primary_state;
                let has_button_event = buttons.f1.is_some() || buttons.stand.is_some() || buttons.walking.is_some();
                if has_button_event {
                    info!(
                        target: "primary_state_filter::input",
                        ?buttons,
                        is_safe_pose = *is_safe_pose,
                        previous_primary_state = ?previous_primary_state,
                        "received button input"
                    );
                }
                primary_state_filter.update_with_buttons(&buttons, *is_safe_pose);
                if primary_state_filter.primary_state != previous_primary_state {
                    info!(
                        target: "primary_state_filter::input",
                        ?buttons,
                        is_safe_pose = *is_safe_pose,
                        previous_primary_state = ?previous_primary_state,
                        primary_state = ?primary_state_filter.primary_state,
                        "primary state changed from buttons"
                    );
                }
            }
            received_controller_input = controller_input_sub.recv() => {
                let controller_input = received_controller_input?;

                primary_state_filter.update_with_controller_input(&controller_input);
            }
        }

        if let Some(injected_primary_state) = parameters.injected_primary_state {
            let previous_primary_state = primary_state_filter.primary_state;
            primary_state_filter.update_with_injected_primary_state(injected_primary_state);
            if primary_state_filter.primary_state != previous_primary_state {
                info!(
                    target: "primary_state_filter::input",
                    previous_primary_state = ?previous_primary_state,
                    primary_state = ?primary_state_filter.primary_state,
                    "primary state changed from injected parameter"
                );
            }
        }

        primary_state_pub
            .publish(node.clock().now(), &primary_state_filter.primary_state)
            .await?;
    }
}

async fn read_initial_state(booster_session: &zenoh::Session) -> Result<PrimaryState> {
    const REQUEST_TIMEOUT: Duration = Duration::from_millis(100);
    const RETRY_DELAY: Duration = Duration::from_millis(100);

    let client = LocoClient::new(booster_session).await?;
    loop {
        match client.get_mode(REQUEST_TIMEOUT).await {
            Ok(mode) => {
                if let Some(state) = state_from_startup_mode(mode) {
                    return Ok(state);
                }
            }
            Err(error) => {
                warn!(error = %format_args!("{error:#}"), "failed to read Booster startup mode")
            }
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

fn state_from_startup_mode(mode: RobotMode) -> Option<PrimaryState> {
    match mode {
        RobotMode::Unknown => None,
        RobotMode::Damping => Some(PrimaryState::Damping),
        RobotMode::Prepare | RobotMode::Walking | RobotMode::Custom | RobotMode::Soccer => {
            Some(PrimaryState::Prepare)
        }
    }
}

struct PrimaryStateFilter {
    pub primary_state: PrimaryState,
}

impl PrimaryStateFilter {
    fn update_with_filtered_game_controller_state(
        &mut self,
        filtered_game_controller_state: &FilteredGameControllerState,
        player_number: PlayerNumber,
    ) {
        let is_penalized = filtered_game_controller_state.penalties[player_number].is_some();
        let filtered_game_state = filtered_game_controller_state.game_state;
        let is_penalty_shootout = matches!(
            filtered_game_controller_state.game_phase,
            GamePhase::PenaltyShootout { .. }
        );

        self.primary_state = match (self.primary_state, filtered_game_state) {
            (PrimaryState::Damping, _) => PrimaryState::Damping,
            (PrimaryState::Initial, FilteredGameState::Set) if is_penalty_shootout => {
                PrimaryState::Set
            }
            (PrimaryState::Initial, game_state) => {
                game_state_to_primary_state(game_state, is_penalized)
            }
            (PrimaryState::Finished, FilteredGameState::Ready) => {
                game_state_to_primary_state(FilteredGameState::Ready, is_penalized)
            }
            (PrimaryState::Ready, FilteredGameState::Set) if !is_penalized => PrimaryState::Set,
            (
                PrimaryState::Ready
                | PrimaryState::Playing
                | PrimaryState::Set
                | PrimaryState::Finished,
                FilteredGameState::Initial,
            ) if !is_penalized => PrimaryState::Initial,
            (PrimaryState::Set, FilteredGameState::Playing { .. }) if !is_penalized => {
                PrimaryState::Playing
            }
            (PrimaryState::Playing, FilteredGameState::Ready) if !is_penalized => {
                PrimaryState::Ready
            }
            (state, FilteredGameState::Finished)
                if !matches!(state, PrimaryState::Damping | PrimaryState::Prepare) =>
            {
                PrimaryState::Finished
            }
            (state, _)
                if is_penalized
                    && !matches!(state, PrimaryState::Damping | PrimaryState::Prepare) =>
            {
                PrimaryState::Penalized
            }
            (state, FilteredGameState::Stop)
                if !matches!(state, PrimaryState::Damping | PrimaryState::Prepare) =>
            {
                PrimaryState::Stop
            }
            (PrimaryState::Stop, game_state) => {
                game_state_to_primary_state(game_state, is_penalized)
            }
            (PrimaryState::Penalized, game_state) if !is_penalized => {
                game_state_to_primary_state(game_state, false)
            }
            _ => self.primary_state,
        }
    }

    fn update_with_buttons(
        &mut self,
        buttons: &Buttons<Option<ButtonPressType>>,
        is_safe_pose: bool,
    ) {
        self.primary_state = match (self.primary_state, buttons) {
            (
                _,
                Buttons {
                    f1: Some(ButtonPressType::Short),
                    ..
                },
            ) => PrimaryState::Damping,
            (
                _,
                Buttons {
                    stand: Some(ButtonPressType::Short),
                    ..
                },
            ) => PrimaryState::Prepare,
            (
                PrimaryState::Prepare,
                Buttons {
                    stand: Some(ButtonPressType::Long),
                    ..
                },
            ) if is_safe_pose => PrimaryState::Initial,
            (
                PrimaryState::Initial,
                Buttons {
                    walking: Some(ButtonPressType::Long),
                    ..
                },
            ) => PrimaryState::Playing,
            _ => self.primary_state,
        }
    }

    fn update_with_injected_primary_state(&mut self, injected_primary_state: PrimaryState) {
        if matches!(
            self.primary_state,
            PrimaryState::Damping | PrimaryState::Prepare
        ) {
            return;
        }
        self.primary_state = injected_primary_state
    }

    fn update_with_controller_input(&mut self, controller_input: &ControllerInput) {
        if controller_input.is_pressed(Button::West) {
            log::warn!("Primary state DAMPING triggered by controller action");
            self.primary_state = PrimaryState::Damping;
        }
    }
}

fn game_state_to_primary_state(game_state: FilteredGameState, is_penalized: bool) -> PrimaryState {
    if is_penalized {
        if game_state == FilteredGameState::Finished {
            return PrimaryState::Finished;
        }
        PrimaryState::Penalized
    } else {
        match game_state {
            FilteredGameState::Initial => PrimaryState::Initial,
            FilteredGameState::Ready => PrimaryState::Ready,
            FilteredGameState::Set => PrimaryState::Set,
            FilteredGameState::Playing { .. } => PrimaryState::Playing,
            FilteredGameState::Finished => PrimaryState::Finished,
            FilteredGameState::Stop => PrimaryState::Stop,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game_state(game_state: FilteredGameState) -> FilteredGameControllerState {
        FilteredGameControllerState {
            game_state,
            opponent_game_state: game_state,
            half: hsl_network_messages::Half::First,
            remaining_time_in_half: std::time::Duration::ZERO,
            game_phase: hsl_network_messages::GamePhase::Normal,
            kicking_team: None,
            penalties: Default::default(),
            remaining_number_of_messages: 0,
            sub_state: None,
            global_field_side: types::field_dimensions::GlobalFieldSide::Home,
            new_own_penalties_last_cycle: Default::default(),
            new_opponent_penalties_last_cycle: Default::default(),
        }
    }

    #[test]
    fn ready_after_finished_when_initial_was_missed() {
        for penalized in [false, true] {
            for (start, expected) in [
                (
                    PrimaryState::Finished,
                    if penalized {
                        PrimaryState::Penalized
                    } else {
                        PrimaryState::Ready
                    },
                ),
                (PrimaryState::Damping, PrimaryState::Damping),
                (PrimaryState::Prepare, PrimaryState::Prepare),
            ] {
                let mut filter = PrimaryStateFilter {
                    primary_state: start,
                };
                let mut game = game_state(FilteredGameState::Ready);
                game.penalties[PlayerNumber::One] = penalized.then(Default::default);
                filter.update_with_filtered_game_controller_state(&game, PlayerNumber::One);
                assert_eq!(filter.primary_state, expected);
            }
        }
    }

    #[test]
    fn unknown_mode_stays_pending_and_only_observed_damping_starts_in_damping() {
        assert_eq!(state_from_startup_mode(RobotMode::Unknown), None);
        assert_eq!(
            state_from_startup_mode(RobotMode::Damping),
            Some(PrimaryState::Damping)
        );
        for mode in [
            RobotMode::Prepare,
            RobotMode::Custom,
            RobotMode::Walking,
            RobotMode::Soccer,
        ] {
            assert_eq!(state_from_startup_mode(mode), Some(PrimaryState::Prepare));
        }
    }

    #[test]
    fn update_with_buttons_enters_playing_from_initial_with_safe_long_stand_press() {
        let mut primary_state_filter = PrimaryStateFilter {
            primary_state: PrimaryState::Initial,
        };
        let buttons = Buttons {
            f1: None,
            stand: None,
            walking: Some(ButtonPressType::Long),
        };

        primary_state_filter.update_with_buttons(&buttons, true);

        assert_eq!(primary_state_filter.primary_state, PrimaryState::Playing);
    }
}
