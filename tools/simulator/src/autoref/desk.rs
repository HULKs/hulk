//! Match state in the words of the interface.
use game_controller_core::{
    timer::Timer,
    types::{Game, Phase, Side, State},
};

fn halftime(game: &Game) -> bool {
    (game.phase == Phase::FirstHalf && game.state == State::Finished)
        || (game.phase == Phase::SecondHalf
            && game.state == State::Initial
            && game.secondary_timer.get_remaining().is_positive())
}

fn clock(seconds: i64) -> String {
    let sign = if seconds < 0 { "−" } else { "" };
    let seconds = seconds.abs();
    format!("{sign}{}:{:02}", seconds / 60, seconds % 60)
}

fn period(game: &Game) -> &'static str {
    match game.phase {
        _ if halftime(game) => "HT",
        Phase::FirstHalf => "1ST",
        Phase::SecondHalf => "2ND",
        Phase::FirstExtraHalf | Phase::SecondExtraHalf => "ET",
        Phase::PenaltyShootout => "PEN",
    }
}

fn match_clock(game: &Game) -> String {
    clock(if halftime(game) {
        seconds(&game.secondary_timer)
    } else {
        seconds(&game.primary_timer)
    })
}

fn seconds(timer: &Timer) -> i64 {
    timer.get_remaining().whole_seconds()
}

/// Score line and period with the match clock, in the LED scoreboard's capitals.
pub fn scoreboard(game: &Game) -> [String; 2] {
    let [home, away] = [Side::Home, Side::Away].map(|side| game.teams[side].score);
    [
        format!("HULKS {home}:{away} OPP"),
        format!("{} {}", period(game), match_clock(game)).replace('−', "-"),
    ]
}
