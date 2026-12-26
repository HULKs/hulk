//! Exercises the upstream runtime used by the HSL GameController GUI.
use anyhow::{ensure, Result};
use clap::Parser;
use game_controller_core::{
    action::VAction,
    actions::{FreeSetPlay, Penalize, StartSetPlay, Unpenalize, WaitForSetPlay},
    types::{PenaltyCall, PlayerNumber, SetPlay, Side},
};
use game_controller_runtime::{
    cli::Args, connection_status::ConnectionStatus, launch::make_launch_data, shutdown_runtime,
    start_runtime, UiState,
};
use std::{path::PathBuf, time::Duration};

#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(std::env::var("HSL_CHECKOUT")?);
    let exchange = PathBuf::from(std::env::var("HSL_EXCHANGE")?);
    let launch = make_launch_data(
        &root.join("config"),
        Args::parse_from([
            "roundtrip",
            "--competition",
            "middle_advanced",
            "--home-team",
            "24",
            "--away-team",
            "5",
            "--interface",
            "gc",
            "--no-delay",
        ]),
    )?;
    let (sender, mut receiver) = tokio::sync::watch::channel(None);
    let runtime = start_runtime(
        &root.join("config"),
        &exchange.join("logs"),
        &launch.default_settings,
        &launch.teams,
        &launch.network_interfaces,
        Box::new(move |state| {
            sender.send_replace(Some(state));
            Ok(())
        }),
    )
    .await?;
    runtime.ui_notify.notify_one();
    let players: Vec<usize> = if std::env::var("HSL_PLAYERS").as_deref() == Ok("5") {
        (0..5).collect()
    } else {
        vec![2]
    };
    let selfplay = std::env::var("SIMULATOR_TEST_OPPONENTS").is_ok_and(|n| n != "0");
    let sides = if selfplay {
        vec![Side::Home, Side::Away]
    } else {
        vec![Side::Home]
    };
    let all_good = |state: &Option<UiState>| {
        state.as_ref().is_some_and(|state| {
            sides.iter().all(|&side| {
                players
                    .iter()
                    .all(|&player| state.connection_status[side][player] == ConnectionStatus::Good)
            })
        })
    };
    let result: Result<()> = async {
        runtime
            .action_sender
            .send(VAction::StartSetPlay(StartSetPlay {
                side: Some(Side::Home),
                set_play: SetPlay::KickOff,
            }))?;
        tokio::time::timeout(Duration::from_secs(60), receiver.wait_for(all_good)).await??;
        println!("GameController accepted all configured return messages (connection=Good)");
        let mut stages = vec!["ready", "penalized", "unpenalized"];
        if selfplay { stages.extend(["opponent_penalized", "opponent_unpenalized"]); }
        stages.extend(["whistle_in_set", "paused_clock"]);
        for stage in stages {
            tokio::time::timeout(Duration::from_secs(60), async {
                while !exchange.join(stage).exists() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await?;
            match stage {
                "ready" => runtime.action_sender.send(VAction::Penalize(Penalize {
                    side: Side::Home,
                    player: PlayerNumber::new(3),
                    call: PenaltyCall::RequestForPickUp,
                }))?,
                "penalized" => runtime.action_sender.send(VAction::Unpenalize(Unpenalize {
                    side: Side::Home,
                    player: PlayerNumber::new(3),
                    force: true,
                }))?,
                "unpenalized" if selfplay => runtime.action_sender.send(VAction::Penalize(Penalize {
                    side: Side::Away, player: PlayerNumber::new(3), call: PenaltyCall::RequestForPickUp,
                }))?,
                "opponent_penalized" => runtime.action_sender.send(VAction::Unpenalize(Unpenalize {
                    side: Side::Away, player: PlayerNumber::new(3), force: true,
                }))?,
                "unpenalized" | "opponent_unpenalized" => runtime.action_sender.send(VAction::WaitForSetPlay(WaitForSetPlay))?,
                "whistle_in_set" => runtime.action_sender.send(VAction::FreeSetPlay(FreeSetPlay))?,
                _ => {}
            }
        }
        // Require loss and recovery of Good status, rather than accepting a
        // still-fresh return packet from before the pause.
        tokio::time::timeout(Duration::from_secs(10), receiver.wait_for(|state| !all_good(state))).await??;
        std::fs::write(exchange.join("returns_paused"), b"observed")?;
        let state = tokio::time::timeout(Duration::from_secs(10), receiver.wait_for(all_good)).await??;
        std::fs::write(exchange.join("returns_resumed"), b"accepted")?;
        let game = &state.as_ref().expect("connected controller").game;
        for &side in &sides {
            ensure!(game.teams[side].message_budget < 12000, "GameController did not account for {side:?} teammate traffic");
        }
        println!("Upstream HSL runtime roundtrip passed: Ready, penalty, removal, whistle in Set, independent match clock while robotics paused, resumed returns");
        Ok(())
    }
    .await;
    shutdown_runtime(&runtime).await;
    result
}
