//! The embedded referee's part of the interface: score bug, match calls and the referee
//! sheet. Legality and effects stay in [`Engine`]; this module only presents them.
use super::{
    calls::{self, Call, PENALTIES, RESTARTS},
    engine::{Engine, Event, Origin},
    side,
};
use crate::{RobotId, TeamId, TeamNames, theme};
use bevy_egui::egui::{self, Color32, Response, RichText, Sense, Ui, WidgetInfo, WidgetType};
use egui_material_icons::icons;
use game_controller_core::{
    timer::Timer,
    types::{Game, Penalty, PenaltyCall, Phase, PlayerNumber, SetPlay, Side, State},
};
use std::time::Duration;

/// How long a new decision stays announced in the scene and marked in the log.
const FRESH: Duration = Duration::from_millis(3000);

/// The GameController's lamp: green while the ball is in play, amber while robots position.
fn state(game: &Game) -> (&'static str, Color32) {
    if game.stopped {
        return ("Stopped", theme::RED);
    }
    match game.state {
        State::Initial => ("Initial", theme::MUTED),
        State::Ready => ("Ready", theme::AMBER),
        State::Set => ("Set", theme::AMBER),
        State::Playing => ("Playing", theme::GREEN),
        State::Finished if game.phase == Phase::FirstHalf => ("Half finished", theme::MUTED),
        State::Finished => ("Full time", theme::MUTED),
        State::Timeout => ("Timeout", theme::AMBER),
    }
}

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

fn timer_running(timer: &Timer) -> bool {
    matches!(timer, Timer::Started { .. })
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
pub fn scoreboard(game: &Game, names: TeamNames) -> [String; 2] {
    let [home, away] = [Side::Home, Side::Away].map(|side| game.teams[side].score);
    let [left, right] = names.labels(true);
    [
        format!("{left} {home}:{away} {right}"),
        format!("{} {}", period(game), match_clock(game)).replace('−', "-"),
    ]
}

/// Fixture and score.
pub fn score(ui: &mut Ui, game: &Game, compact: bool, names: TeamNames) {
    let [home, away] = [Side::Home, Side::Away].map(|side| game.teams[side].score);
    let kicking = game
        .kicking_side
        .filter(|_| game.phase != Phase::PenaltyShootout)
        .map(super::team);
    let fixture = theme::fixture(
        ui,
        &format!("{home} – {away}"),
        kicking,
        names.labels(compact),
    );
    fixture.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Label,
            true,
            format!("{} {home}, {} {away}", names.0[0], names.0[1]),
        )
    });
    if let Some(team) = kicking {
        fixture.on_hover_text(format!("{} {}", names.get(team), kicking_role(game)));
    }
}

/// Match clock and state of play.
pub fn status(ui: &mut Ui, game: &Game, compact: bool, names: TeamNames) {
    theme::glass()
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(12, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 20.0;
                ui.label(theme::heading(period(game)));
                theme::digits(ui, &match_clock(game), 20.0, theme::CHALK)
                    .on_hover_text("Match time remaining; it runs with simulation time");
                ui.add_space(6.0);
                let (label, color) = state(game);
                let (lamp, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), Sense::hover());
                ui.painter().circle_filled(lamp.center(), 4.5, color);
                ui.label(RichText::new(label).color(color))
                    .on_hover_text("GameController state sent to every robot");
                if game.set_play != SetPlay::NoSetPlay {
                    let restart = calls::set_play_label(game.set_play);
                    ui.weak(match game.kicking_side {
                        Some(side) if !compact => {
                            format!("{restart}, {}", names.get(super::team(side)))
                        }
                        _ => restart.to_owned(),
                    });
                }
                if timer_running(&game.secondary_timer) && game.state != State::Initial {
                    let time = clock(seconds(&game.secondary_timer));
                    theme::digits(ui, &time, 17.0, theme::MUTED).on_hover_text(match game.state {
                        State::Ready => "Time left to reach positions",
                        State::Timeout => "Time left in the timeout",
                        _ => "Time left for the restart",
                    });
                }
            });
        });
}

fn kicking_role(game: &Game) -> &'static str {
    if game.set_play == SetPlay::KickOff || matches!(game.state, State::Initial | State::Timeout) {
        "kicks off"
    } else {
        "takes the restart"
    }
}

/// Marks the next step of the match.
const ICON: &str = icons::ICON_SKIP_NEXT.codepoint;

/// Halt the match, or resume a halted one.
fn stop_call(game: &Game) -> Call {
    if game.stopped {
        Call::ResumePlay
    } else {
        Call::StopPlay
    }
}

/// The two calls every match needs: halt or resume play, and the next step.
pub fn match_calls(ui: &mut Ui, engine: &mut Engine, compact: bool) {
    let game = engine.core.get_game(false);
    let (stop, next) = (stop_call(game), Call::next(game));
    // Both buttons keep the width of their longest label, so nothing moves with the match.
    let font = egui::TextStyle::Button.resolve(ui.style());
    let width = |labels: &[&str]| {
        let labels = labels.iter();
        let labels: Vec<_> = labels
            .map(|label| theme::icon_label(ICON, label, compact))
            .collect();
        egui::vec2(theme::button_width(ui, &font, &labels).max(36.0), 36.0)
    };
    let stop_size = width(&["Stop play", "Resume play"]);
    let next_size = width(&[
        "Ready",
        "Set",
        "Whistle",
        "Ball free",
        "Second half",
        "Next",
    ]);
    sized_call(ui, engine, stop, compact, stop_size, Some("Shift+Space"));
    if let Some(next) = next {
        sized_call(ui, engine, next, compact, next_size, Some("N"));
    } else {
        let text = theme::icon_label(ICON, "Next", compact);
        ui.add_enabled(false, egui::Button::new(text).min_size(next_size))
            .on_disabled_hover_text("No step is due while the match runs");
    }
}

/// A button for one call, disabled with the core's reason when it is not allowed now.
fn call_button(ui: &mut Ui, engine: &mut Engine, call: Call) -> Response {
    sized_call(ui, engine, call, false, egui::Vec2::ZERO, None)
}

fn sized_call(
    ui: &mut Ui,
    engine: &mut Engine,
    call: Call,
    compact: bool,
    size: egui::Vec2,
    shortcut: Option<&str>,
) -> Response {
    let allowed = engine.allowed(call);
    let game = engine.core.get_game(false);
    let icon = match call {
        Call::StopPlay => Some(icons::ICON_BACK_HAND.codepoint),
        Call::ResumePlay => Some(icons::ICON_PLAY_ARROW.codepoint),
        Call::Whistle => Some(icons::ICON_SPORTS.codepoint),
        Call::Kickoff | Call::Set | Call::BallFree | Call::SecondHalf => Some(ICON),
        _ => None,
    };
    let label = call.label();
    let text = icon.map_or_else(
        || label.clone(),
        |icon| theme::icon_label(icon, &label, compact),
    );
    let button = if call == Call::ResumePlay {
        // A stopped match needs attention; make its way out the obvious action.
        egui::Button::new(RichText::new(text).color(theme::INK)).fill(theme::AMBER)
    } else {
        egui::Button::new(text)
    };
    let hint = match shortcut {
        Some(shortcut) => format!("{label}: {} ({shortcut})", call.hint(game, engine.names)),
        None => call.hint(game, engine.names),
    };
    let response = ui
        .add_enabled(allowed, button.min_size(size))
        .on_hover_text(hint)
        .on_disabled_hover_text(call.refusal(game, engine.names));
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, allowed, &label));
    if response.clicked() {
        let _ = engine.call(call);
    }
    response
}

/// Keyboard calls from the running panel: Shift+Space stops or resumes play, N advances.
pub fn shortcut(engine: &mut Engine, stop: bool, next: bool) {
    let game = engine.core.get_game(false);
    let call = if stop {
        Some(stop_call(game))
    } else if next {
        Call::next(game)
    } else {
        None
    };
    // Refusals are logged and shown like any other call.
    if let Some(call) = call {
        let _ = engine.call(call);
    }
}

/// Every match, team and card call beside the decision log.
pub fn sheet(ui: &mut Ui, engine: &mut Engine) {
    theme::toggle(ui, &mut engine.enabled, "Automatic calls").on_hover_text(
        "Judge goals, exits, positioning and stuck play from physics.\n\
         Off keeps penalty handling and the network roundtrip for manual calls.",
    );
    ui.horizontal_wrapped(|ui| {
        for call in [
            Call::DroppedBall,
            Call::FinishHalf,
            Call::AddMinute,
            Call::RefereeTimeout,
        ] {
            call_button(ui, engine, call);
        }
    });
    for team in TeamId::ALL {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let (rail, _) = ui.allocate_exact_size(egui::vec2(4.0, 18.0), Sense::hover());
            ui.painter().rect_filled(rail, 2.0, theme::team_color(team));
            ui.label(theme::heading(&engine.names.get(team)).color(theme::CHALK));
        });
        ui.horizontal_wrapped(|ui| {
            call_button(ui, engine, Call::Goal(team));
            call_button(ui, engine, Call::Timeout(team));
            for set_play in RESTARTS {
                call_button(ui, engine, Call::Restart(team, set_play));
            }
        });
    }
    ui.add_space(8.0);
    ui.label(theme::heading("Decisions"));
    log(ui, engine);
}

/// The player's penalty and the time it still has to serve.
pub fn penalty(game: &Game, id: RobotId) -> Option<(String, Color32)> {
    let player = &game.teams[side(id.team)][PlayerNumber::new(id.number)];
    let label = calls::penalty_label(player.penalty);
    let color = match player.penalty {
        Penalty::NoPenalty => return None,
        Penalty::SentOff => theme::RED,
        _ => theme::AMBER,
    };
    let text = if timer_running(&player.penalty_timer) {
        format!("{label}  {}", clock(seconds(&player.penalty_timer)))
    } else {
        label.to_owned()
    };
    Some((text, color))
}

/// Penalize or release one player; calls the core refuses now stay visible but disabled.
pub fn player_calls(ui: &mut Ui, engine: &mut Engine, id: RobotId) {
    // Cards stay possible for every player still in the match.
    let open = !matches!(
        calls::player_penalty(engine.core.get_game(false), id),
        Penalty::SentOff | Penalty::Substitute
    );
    ui.add_enabled_ui(open, |ui| {
        let button = egui::Button::new("Penalize").min_size(theme::CARD_BUTTON);
        egui::containers::menu::MenuButton::from_button(button)
            .ui(ui, |ui| {
                for call in PENALTIES {
                    if call == PenaltyCall::Caution {
                        ui.separator();
                    }
                    if call_button(ui, engine, Call::Penalize(id, call)).clicked() {
                        ui.close();
                    }
                }
            })
            .0
            .on_disabled_hover_text(format!("{} cannot be penalized now", calls::short(id)));
    });
    let release = Call::Release(id);
    sized_call(ui, engine, release, false, theme::CARD_BUTTON, None);
}

fn origin_icon(ui: &mut Ui, event: &Event) {
    let (icon, color, hint) = match (event.origin, event.accepted) {
        (_, false) => (icons::ICON_BLOCK.codepoint, theme::RED, "Not applied"),
        (Origin::Operator, true) => (icons::ICON_PERSON.codepoint, theme::CHALK, "Your call"),
        (Origin::Automatic, true) => (
            icons::ICON_SPORTS.codepoint,
            theme::MUTED,
            "Automatic referee",
        ),
    };
    ui.label(RichText::new(icon).color(color))
        .on_hover_text(hint);
}

/// The decision, marked when the core refused it.
fn decision(event: &Event) -> RichText {
    let text = RichText::new(&event.text);
    if event.accepted {
        text
    } else {
        text.color(theme::RED)
    }
}

/// Newest decisions first; new ones are briefly marked so a click visibly lands.
fn log(ui: &mut Ui, engine: &Engine) {
    if engine.events.is_empty() {
        ui.weak("Calls appear here once the match starts.");
        return;
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for event in engine.events.iter().rev() {
            let fresh = 1.0 - event.logged.elapsed().as_secs_f32() / FRESH.as_secs_f32();
            let background = ui.painter().add(egui::Shape::Noop);
            let row = ui.horizontal(|ui| {
                let time = clock(event.time.as_secs() as i64);
                ui.label(RichText::new(time).monospace().weak())
                    .on_hover_text("Simulation time");
                origin_icon(ui, event);
                ui.add(egui::Label::new(decision(event)).wrap());
            });
            if fresh > 0.0 {
                let area = row.response.rect.expand(2.0);
                let color = theme::CHALK.gamma_multiply(0.2 * fresh);
                ui.painter()
                    .set(background, egui::Shape::rect_filled(area, 4, color));
            }
        }
    });
}

/// Announce the latest decision below the score bug.
pub fn announcement(ui: &mut Ui, engine: &Engine) {
    let Some(event) = engine.events.back() else {
        return;
    };
    let age = event.logged.elapsed();
    if age >= FRESH {
        return;
    }
    ui.set_opacity(((FRESH - age).as_secs_f32() * 3.0).min(1.0));
    theme::glass().corner_radius(10).show(ui, |ui| {
        ui.horizontal(|ui| {
            origin_icon(ui, event);
            ui.label(decision(event).font(theme::display(19.0)));
        });
    });
}
