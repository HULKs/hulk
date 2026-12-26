//! The running simulator's interface. The scene fills the window; everything else floats:
//! score bug on top, line-ups at the sides, the selected player and the control dock below.
use bevy::prelude::{DetectChangesMut, Mut, Resource, Transform, World};
use bevy_egui::egui::{
    self, Align2, Color32, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo,
    WidgetType,
    containers::menu::{MenuButton, MenuConfig},
    vec2,
};
use egui_material_icons::icons;

use crate::{
    Graphics, RobotId, TeamId,
    autoref::{self, AutoRef, desk},
    bevy_mujoco::{SharedPhysics, SimulationMode},
    buttons::BodyButtons,
    robot_namespace, scene, simulation,
    team::{self, Member, Team},
    theme,
    viewport::{View, Viewport},
};

const SHEET_WIDTH: f32 = 306.0;
const CARD_WIDTH: f32 = 262.0;
/// Below this width the referee sheet starts under the score instead of beside it.
const ROOMY: f32 = 1060.0;

/// A running match and the state of its interface.
#[derive(Resource)]
pub(crate) struct Match {
    // Stop and join physics before the team drops its node resources.
    worker: simulation::PhysicsWorker,
    _selection: Option<tokio_util::task::AbortOnDropHandle<()>>,
    physics: SharedPhysics,
    team: Team,
    buttons: BodyButtons,
    viewport: Viewport,
    error: Option<String>,
    pending_robot: Option<tokio_util::task::AbortOnDropHandle<Result<RobotId, String>>>,
    started: ros_z::time::Time,
    /// Whether the referee sheet is open.
    desk: bool,
    /// Whether the dock asks to end the session.
    ending: bool,
    /// Size of the control dock in the last frame, to place the player card around it.
    dock: Vec2,
}

impl Drop for Match {
    fn drop(&mut self) {
        self.team.cancel();
        self.worker.stop();
        #[cfg(all(unix, feature = "external"))]
        if let Err(error) = self.team.stop_external(self.error.is_some()) {
            tracing::error!("Failed to stop external players: {error:#}");
        }
        if let Some(task) = self.pending_robot.take() {
            let _ = self.team.runtime().block_on(task);
        }
        if let Some(member) = self.team.selected() {
            let _ = self.buttons.cancel(&member.io);
        }
    }
}

impl Match {
    /// Start the physics worker. The simulation keeps the mode that `physics` has.
    pub(crate) fn new(team: Team, physics: SharedPhysics) -> Self {
        Self {
            worker: simulation::PhysicsWorker::start_team(physics.clone(), team.clone()),
            _selection: team.publish_selection(),
            physics,
            started: team.now(),
            team,
            buttons: BodyButtons::default(),
            viewport: Viewport::default(),
            error: None,
            pending_robot: None,
            desk: false,
            ending: false,
            dock: Vec2::ZERO,
        }
    }

    /// Fill the window. Returns whether the operator ended the session.
    pub(crate) fn ui(&mut self, ui: &mut Ui, world: &mut World) -> bool {
        let bounds = ui.available_rect_before_wrap();
        if let Some(error) = self.worker.poll() {
            // Do not touch physics after a worker panic may have poisoned its mutex.
            self.error = Some(error);
            ui.painter().rect_filled(bounds, 0.0, theme::INK);
            self.errors(ui, bounds, None);
            // Nothing is left to lose, so end without asking.
            return theme::floating(ui, "dock", bounds, Align2::CENTER_BOTTOM, end_session).inner;
        }
        self.poll_addition();
        let team = self.team.clone();
        self.keys(ui, team.referee());

        let selected = Some(self.selected().id);
        self.viewport.input(ui, bounds, world, selected);
        self.viewport.paint(ui, bounds, world, selected);
        if let Some(id) = self.viewport.take_selection() {
            self.select(id);
        }
        // Follow the display's refresh rate. A fixed delay skips refreshes at an uneven pace.
        ui.ctx().request_repaint();
        if self.viewport.captured() {
            // The body buttons are hidden now, so do not leave one held.
            self.release_button();
            return false;
        }

        // Only the opponents' line-up makes way for the sheet, so that the controls stay put.
        let sheet = team.referee().filter(|_| self.desk);
        let roomy = if sheet.is_some() {
            ROOMY
        } else {
            theme::COMPACT
        };
        let mut aside = vec2(0.0, if bounds.width() < roomy { 92.0 } else { 0.0 });
        if let Some(referee) = sheet {
            self.sheet(ui, bounds, aside.y, referee);
            aside.x = SHEET_WIDTH + 8.0;
        }
        let members = team.members();
        self.top(ui, bounds, team.referee());
        self.line_ups(ui, bounds, aside, &members, &team);
        self.player_card(ui, bounds, &team);
        self.errors(ui, bounds, Some(&members));
        self.dock_ui(ui, bounds, world, &team)
    }

    fn selected(&self) -> Member {
        self.team
            .selected()
            .expect("team always has a selected player")
    }

    fn select(&mut self, id: RobotId) {
        if id != self.selected().id {
            self.release_button();
        }
        // Re-selecting the same robot also redirects a manually changed Twix window.
        self.team.select(id);
    }

    fn release_button(&mut self) {
        if let Err(error) = self.buttons.cancel(&self.selected().io) {
            self.error = Some(format!("{error:#}"));
        }
    }

    fn toggle_pause(&self) {
        if self.error.is_none() && self.worker.ready() {
            self.physics.toggle_mode();
        }
    }

    fn poll_addition(&mut self) {
        if let Some(task) = &mut self.pending_robot
            && task.is_finished()
        {
            match self.team.runtime().block_on(task) {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => self.error = Some(error),
                Err(error) => self.error = Some(format!("Robot startup failed: {error}")),
            }
            self.pending_robot = None;
        }
    }

    fn keys(&mut self, ui: &mut Ui, referee: Option<&AutoRef>) {
        if ui.ctx().text_edit_focused() || egui::Popup::is_any_open(ui.ctx()) {
            return;
        }
        use egui::{Key, Modifiers};
        let pressed =
            |modifiers, key| ui.input_mut(|input| consume_fresh_key(input, modifiers, key));
        // Flying takes over the keyboard, except for Space. Shift only speeds it up then.
        if !self.viewport.captured() {
            if let Some(referee) = referee {
                let stop = pressed(Modifiers::SHIFT, Key::Space);
                let next = pressed(Modifiers::NONE, Key::N);
                if pressed(Modifiers::NONE, Key::R) {
                    self.desk = !self.desk;
                }
                desk::shortcut(&mut referee.engine.lock().unwrap(), stop, next);
            }
            for (view, key) in
                View::ALL
                    .into_iter()
                    .zip([Key::Num1, Key::Num2, Key::Num3, Key::Num4])
            {
                if pressed(Modifiers::NONE, key) {
                    self.viewport.show(view);
                }
            }
        }
        // Leave Space to a widget with the keyboard focus, which it activates.
        let free = ui.memory(|memory| memory.focused().is_none())
            && !ui.input(|input| input.modifiers.shift);
        if free && ui.input_mut(|input| consume_fresh_key(input, Modifiers::NONE, Key::Space)) {
            self.toggle_pause();
        }
    }

    fn top(&self, ui: &Ui, bounds: Rect, referee: Option<&AutoRef>) {
        let compact = bounds.width() < theme::COMPACT;
        let row = |id, y, content: &mut dyn FnMut(&mut Ui)| {
            theme::floating_inset(ui, id, bounds, Align2::CENTER_TOP, vec2(0.0, y), content);
        };
        let Some(referee) = referee else {
            row("score", 0.0, &mut |ui| {
                theme::fixture(ui, "VS", None, self.team.names().labels(compact))
                    .on_hover_text("Game state comes from an external HSL GameController");
            });
            return;
        };
        let engine = referee.engine.lock().unwrap();
        let game = engine.core.get_game(false);
        row("score", 0.0, &mut |ui| {
            desk::score(ui, game, compact, self.team.names())
        });
        row("status", 50.0, &mut |ui| {
            desk::status(ui, game, compact, self.team.names())
        });
        row("announcement", 94.0, &mut |ui| {
            desk::announcement(ui, &engine)
        });
    }

    /// Both teams' players at the sides, with their LED, penalty and a free slot to fill.
    /// The opponents' move `aside`.
    fn line_ups(&mut self, ui: &Ui, bounds: Rect, aside: Vec2, members: &[Member], team: &Team) {
        let current = self.selected().id;
        for side in TeamId::ALL {
            // Leave the full width of a narrow panel to the score bug.
            let below = if bounds.width() < theme::COMPACT {
                92.0
            } else {
                0.0
            };
            let (id, anchor, inset) = match side {
                TeamId::Hulks => ("hulks", Align2::LEFT_TOP, vec2(0.0, below)),
                TeamId::Opponents => ("opponents", Align2::RIGHT_TOP, aside),
            };
            let add = theme::floating_inset(ui, id, bounds, anchor, inset, |ui| {
                let players: Vec<_> = members
                    .iter()
                    .filter(|member| member.id.team == side)
                    .map(|member| {
                        let selected = current == member.id;
                        let penalty = team.referee().and_then(|referee| {
                            let engine = referee.engine.lock().unwrap();
                            desk::penalty(engine.core.get_game(false), member.id)
                        });
                        let note = penalty.map(|(text, color)| {
                            let color = if selected { theme::INK } else { color };
                            ui.painter()
                                .layout_no_wrap(text, theme::display(16.0), color)
                        });
                        let width = 54.0 + note.as_ref().map_or(0.0, |note| note.size().x + 10.0);
                        (member, selected, note, width)
                    })
                    .collect();
                // Right-aligned content would otherwise claim all the space it can get.
                ui.set_max_width(players.iter().map(|chip| chip.3).fold(54.0, f32::max));
                ui.with_layout(egui::Layout::top_down(anchor.x()), |ui| {
                    let count = players.len();
                    for (member, selected, note, width) in players {
                        if player_chip(ui, member, selected, note, width).clicked() {
                            self.select(member.id);
                        }
                    }
                    if self.pending_robot.is_some() {
                        ui.add(egui::Spinner::new().size(30.0));
                        return false;
                    }
                    let add = egui::Button::new(icons::ICON_ADD.codepoint)
                        .fill(theme::INK.gamma_multiply(0.7))
                        .min_size(vec2(38.0, 30.0));
                    // External clients receive the full, fixed roster at startup.
                    count < 5
                        && team.can_add()
                        && ui
                            .add_enabled(self.worker.ready(), add)
                            .on_hover_text(format!("Add a player to {}", team.names().get(side)))
                            .clicked()
                })
                .inner
            })
            .inner;
            if add {
                self.add_robot(side, team);
            }
        }
    }

    fn add_robot(&mut self, side: TeamId, team: &Team) {
        let physics = self.physics.view();
        // Include members whose model addition is still queued.
        let occupied: Vec<_> = team
            .members()
            .iter()
            .map(|member| {
                member
                    .entity
                    .and_then(|entity| physics.object_pose(entity))
                    .unwrap_or(member.pose)
            })
            .collect();
        let field = &team.configuration().field.dimensions;
        let Some(pose) = team::vacant_spawn(field, &occupied, team.away(side)) else {
            self.error = Some("No free sideline spawn position".into());
            return;
        };
        let (team, runtime) = (team.clone(), team.runtime().clone());
        self.pending_robot = Some(tokio_util::task::AbortOnDropHandle::new(
            runtime.clone().spawn_blocking(move || {
                runtime
                    .block_on(team.add(side, pose))
                    .map_err(|error| format!("{error:#}"))
            }),
        ));
    }

    /// The selected player's state, body buttons and calls.
    fn player_card(&mut self, ui: &Ui, bounds: Rect, team: &Team) {
        let selected = self.selected();
        // Above the dock when both do not fit next to each other.
        let beside = bounds.width() / 2.0 - self.dock.x / 2.0 > CARD_WIDTH + theme::MARGIN + 8.0;
        let raised = if beside { 0.0 } else { self.dock.y + 8.0 };
        let inset = vec2(0.0, raised);
        let anchor = Align2::LEFT_BOTTOM;
        theme::floating_inset(ui, "player", bounds, anchor, inset, |ui| {
            theme::glass().show(ui, |ui| {
                ui.set_width(CARD_WIDTH - 16.0);
                ui.horizontal(|ui| {
                    let (badge, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
                    theme::jersey_badge(
                        ui.painter(),
                        badge,
                        theme::jersey_color(&selected),
                        &selected.id.number.to_string(),
                    );
                    let name = RichText::new(self.team.names().get(selected.id.team));
                    ui.label(name.font(theme::display(22.0)))
                        .on_hover_text(robot_namespace(selected.id));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (lamp, response) =
                            ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        theme::led(ui.painter(), lamp.center(), 6.0, &selected);
                        response.on_hover_text(selected.io.led_color().map_or_else(
                            || "LED: no active command".to_owned(),
                            |led| format!("LED: RGB ({}, {}, {})", led.r, led.g, led.b),
                        ));
                        if let Some(state) = selected.io.hulk().and_then(|io| io.state_label()) {
                            ui.weak(state).on_hover_text("Primary state");
                        }
                    });
                });
                ui.add_enabled_ui(self.worker.ready(), |ui| {
                    ui.horizontal(|ui| {
                        if let Err(error) = self.buttons.ui(ui, &selected.io) {
                            self.error = Some(format!("{error:#}"));
                        }
                    });
                    ui.horizontal(|ui| {
                        let reset = egui::Button::new("Reset").min_size(theme::CARD_BUTTON);
                        let reset = ui.add(reset).on_hover_text(
                            "Return this player to its spawn pose and restart through \
                             Damping, Prepare and Initial. Press Run to continue if paused.",
                        );
                        if reset.clicked() {
                            self.worker.reset_robot(selected.id);
                        }
                        if let Some(referee) = team.referee() {
                            let mut engine = referee.engine.lock().unwrap();
                            desk::player_calls(ui, &mut engine, selected.id);
                        }
                    });
                });
            });
        });
    }

    /// Run, speed, match calls, views and the session, centered below the pitch.
    fn dock_ui(&mut self, ui: &Ui, bounds: Rect, world: &mut World, team: &Team) -> bool {
        let compact = bounds.width() < 1000.0;
        let dock = theme::floating(ui, "dock", bounds, Align2::CENTER_BOTTOM, |ui| {
            let glass = theme::glass().corner_radius(29).inner_margin(7);
            let width = self.dock.x - glass.total_margin().sum().x;
            glass.show(ui, |ui| {
                if self.ending {
                    ui.set_width(width);
                }
                ui.horizontal(|ui| self.controls(ui, world, team, compact))
                    .inner
            })
        });
        self.dock = dock.response.rect.size();
        self.ending &= !dock.response.clicked_elsewhere();
        dock.inner.inner
    }

    fn controls(&mut self, ui: &mut Ui, world: &mut World, team: &Team, compact: bool) -> bool {
        self.transport(ui, team);
        ui.separator();
        if self.ending {
            return self.confirm_end(ui, compact);
        }
        if let Some(referee) = team.referee() {
            desk::match_calls(ui, &mut referee.engine.lock().unwrap(), compact);
            let text = theme::icon_label(icons::ICON_GAVEL.codepoint, "Referee", compact);
            let button = egui::Button::selectable(self.desk, text)
                .frame_when_inactive(true)
                .min_size(vec2(36.0, 36.0));
            let toggle = ui
                .add(button)
                .on_hover_text("Every referee call and the decision log (R)");
            toggle.widget_info(|| {
                WidgetInfo::selected(WidgetType::Button, true, self.desk, "Referee desk (R)")
            });
            self.desk ^= toggle.clicked();
        } else {
            self.scene_actions(ui, world, team, compact);
        }
        ui.separator();
        self.views(ui, world, compact);
        recording(ui, team);
        let power = icons::ICON_POWER_SETTINGS_NEW.codepoint;
        self.ending = round(ui, power, "End session").clicked();
        false
    }

    /// Ending closes the match for good, so the dock asks first. It keeps its size, and the way
    /// back takes the place of the power button.
    fn confirm_end(&mut self, ui: &mut Ui, compact: bool) -> bool {
        let layout = egui::Layout::right_to_left(egui::Align::Center);
        ui.with_layout(layout, |ui| {
            let keep = round(ui, icons::ICON_CLOSE.codepoint, "Keep playing (Esc)").clicked();
            let escape =
                ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            self.ending = !(keep || escape);
            let ended = end_session(ui);
            if !compact {
                ui.add_space(6.0);
                ui.weak("Back to the setup? Recordings are kept.");
            }
            ended
        })
        .inner
    }

    fn transport(&mut self, ui: &mut Ui, team: &Team) {
        let ready = self.worker.ready();
        let paused = self.physics.view().mode == SimulationMode::Paused;
        let label = if paused { "Run" } else { "Pause" };
        let toggle = ui
            .add_enabled_ui(self.error.is_none() && ready, |ui| {
                theme::primary(ui, "", label, vec2(44.0, 44.0), 22)
            })
            .inner;
        let center = toggle.rect.center();
        if paused {
            let corners = [(-5.0, -9.0), (10.0, 0.0), (-5.0, 9.0)];
            ui.painter().add(egui::Shape::convex_polygon(
                corners.map(|(x, y)| center + vec2(x, y)).to_vec(),
                theme::INK,
                Stroke::NONE,
            ));
        } else {
            for x in [-5.0, 5.0] {
                let bar = Rect::from_center_size(center + vec2(x, 0.0), vec2(5.0, 17.0));
                ui.painter().rect_filled(bar, 1.5, theme::INK);
            }
        }
        let toggle = toggle.on_hover_text(format!(
            "{label} physics, robots and match clocks (Space).\n\
                 Stop play is the referee's call and keeps the simulation running."
        ));
        if toggle.clicked() {
            self.toggle_pause();
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.spacing_mut().interact_size.y = 16.0;
            ui.set_width(64.0);
            ui.add_space(3.0);
            let time = clock(team.now().duration_since(self.started));
            theme::digits(ui, &time, 20.0, theme::CHALK)
                .on_hover_text("Simulation time since start; it stops while paused");
            let (pace, color) = match (ready, paused) {
                (true, false) => {
                    let actual = self.worker.actual_speed();
                    (format!("{actual:.2}× real"), theme::MUTED)
                }
                (true, true) => ("Paused".into(), theme::AMBER),
                (false, true) => ("Starting…".into(), theme::AMBER),
                (false, false) => ("Starting…".into(), theme::MUTED),
            };
            ui.label(RichText::new(pace).small().color(color))
                .on_hover_text(
                    "Simulated seconds per real second, measured over the last half second",
                );
        });
        let mut speed = self.worker.speed();
        let font = theme::display(18.0);
        let labels = simulation::Speed::ALL.map(|speed| speed.label().to_owned());
        let width = theme::button_width(ui, &font, &labels);
        let button =
            egui::Button::new(RichText::new(speed.label()).font(font)).min_size(vec2(width, 36.0));
        MenuButton::from_button(button)
            .ui(ui, |ui| {
                ui.label(theme::heading("Speed"));
                ui.horizontal(|ui| {
                    for option in simulation::Speed::ALL {
                        if theme::segment(ui, speed == option, option.label()).clicked() {
                            speed = option;
                        }
                    }
                });
                ui.weak(if team.referee().is_some() {
                    "Physics, robots and the referee keep pace together."
                } else {
                    "The external GameController always runs at 1×."
                });
            })
            .0
            .on_hover_text("Playback speed");
        self.worker.set_speed(speed);
    }

    /// Without the embedded referee, the operator whistles and provides the balls.
    fn scene_actions(&self, ui: &mut Ui, world: &mut World, team: &Team, compact: bool) {
        if theme::action(ui, icons::ICON_SPORTS.codepoint, "Whistle", compact)
            .on_hover_text("Send a whistle detection to every robot")
            .clicked()
        {
            for member in team.members() {
                member.io.whistle();
            }
        }
        let add_ball = ui
            .add_enabled_ui(self.worker.ready(), |ui| {
                theme::action(ui, icons::ICON_SPORTS_SOCCER.codepoint, "Add ball", compact)
            })
            .inner
            .on_hover_text(
                "Place a ball one meter from the center. Delete removes the selected ball.",
            );
        if add_ball.clicked() {
            world.resource_scope(|world, assets: Mut<scene::visual::ObjectVisualAssets>| {
                scene::ball::spawn(
                    &mut world.commands(),
                    &assets.ball,
                    Transform::from_xyz(1.0, 0.0, 0.0),
                );
            });
        }
    }

    fn views(&mut self, ui: &mut Ui, world: &mut World, compact: bool) {
        let text = theme::icon_label(icons::ICON_VIDEOCAM.codepoint, "View", compact);
        let button = egui::Button::new(text).min_size(vec2(36.0, 36.0));
        // Stay open to compare the graphics.
        let config =
            MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let menu = MenuButton::from_button(button).config(config).ui(ui, |ui| {
            ui.set_width(230.0);
            ui.spacing_mut().button_padding.x = 10.0;
            for (index, view) in View::ALL.into_iter().enumerate() {
                let button = egui::Button::new(view.label()).shortcut_text((index + 1).to_string());
                if ui.add(button).clicked() {
                    self.viewport.show(view);
                    ui.close();
                }
            }
            let fly = egui::Button::new("Fly freely").shortcut_text("M");
            if ui.add(fly).clicked() {
                self.viewport.capture(ui.ctx(), true);
                ui.close();
            }
            ui.separator();
            let mut graphics = *world.resource::<Graphics>();
            graphics.ui(ui);
            world.resource_mut::<Graphics>().set_if_neq(graphics);
            ui.separator();
            for (gesture, effect) in [
                ("Drag", "orbit"),
                ("Shift + drag", "move"),
                ("Scroll", "zoom"),
                ("Click a player", "select and place it"),
                ("Drag a ball", "move it"),
            ] {
                ui.horizontal(|ui| {
                    ui.spacing_mut().interact_size.y = 18.0;
                    theme::keycap(ui, gesture);
                    ui.weak(effect);
                });
            }
        });
        menu.0.on_hover_text("Camera views and controls");
    }

    /// Every referee call, from `top` down to the dock.
    fn sheet(&mut self, ui: &Ui, bounds: Rect, top: f32, referee: &AutoRef) {
        let mut below = self.dock.y;
        if bounds.width() < CARD_WIDTH + SHEET_WIDTH + 3.0 * theme::MARGIN {
            // The player's card is in the way too.
            below += 130.0;
        }
        let height = bounds.height() - top - below - 3.0 * theme::MARGIN;
        let (anchor, inset) = (Align2::RIGHT_TOP, vec2(0.0, top));
        theme::floating_inset(ui, "sheet", bounds, anchor, inset, |ui| {
            theme::glass().inner_margin(14).show(ui, |ui| {
                ui.set_width(SHEET_WIDTH - 28.0);
                ui.set_max_height((height - 28.0).max(80.0));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("REFEREE").font(theme::display(22.0)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.desk = !theme::close(ui, "Close (R)");
                    });
                });
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        desk::sheet(ui, &mut referee.engine.lock().unwrap())
                    });
            });
        });
    }

    /// Simulator and recording errors. Dismissing one lets the simulation continue, unless
    /// its cause persists and reports it again.
    fn errors(&mut self, ui: &Ui, bounds: Rect, members: Option<&[Member]>) {
        let recordings = members.unwrap_or_default().iter().filter_map(|member| {
            let (_, error) = member.io.hulk()?.recording_status()?;
            Some(format!("{}: {}", robot_namespace(member.id), error?))
        });
        let errors: Vec<_> = self.error.clone().into_iter().chain(recordings).collect();
        if errors.is_empty() {
            return;
        }
        let dismissed = theme::floating(ui, "errors", bounds, Align2::CENTER_CENTER, |ui| {
            theme::error(ui, &errors.join("\n"))
        });
        if dismissed.inner {
            self.error = None;
        }
    }
}

/// A line-up entry: jersey number, LED and penalty. Clicking selects the player.
fn player_chip(
    ui: &mut Ui,
    member: &Member,
    selected: bool,
    note: Option<std::sync::Arc<egui::Galley>>,
    width: f32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
    let painter = ui.painter();
    let fill = if selected {
        theme::CHALK
    } else {
        theme::INK.gamma_multiply(if response.hovered() { 1.0 } else { 0.84 })
    };
    let edge = Stroke::new(1.0, Color32::from_white_alpha(24));
    painter.rect(rect, 9.0, fill, edge, StrokeKind::Inside);
    if response.has_focus() {
        let focus = Stroke::new(2.0, theme::AMBER);
        painter.rect_stroke(rect, 9.0, focus, StrokeKind::Outside);
    }
    let badge = Rect::from_min_size(rect.min + vec2(5.0, 5.0), vec2(28.0, 24.0));
    theme::jersey_badge(
        painter,
        badge,
        theme::jersey_color(member),
        &member.id.number.to_string(),
    );
    let left = rect.left_center();
    theme::led(painter, left + vec2(43.0, 0.0), 4.0, member);
    if let Some(note) = note {
        let position = left + vec2(54.0, -note.size().y / 2.0);
        painter.galley(position, note, theme::AMBER);
    }
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::Button,
            true,
            selected,
            autoref::short(member.id),
        )
    });
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("Select {}", robot_namespace(member.id)))
}

fn recording(ui: &mut Ui, team: &Team) {
    let Some(member) = team.selected() else {
        return;
    };
    let Some(io) = member.io.hulk() else {
        return;
    };
    let Some((directory, _)) = io.recording_status() else {
        return;
    };
    let (color, description) = if io.mcap_enabled() {
        (theme::RED, "Recording MCAP.")
    } else {
        (theme::MUTED, "MCAP recording is off; logs only.")
    };
    let (lamp, response) = ui.allocate_exact_size(vec2(20.0, 36.0), Sense::hover());
    ui.painter().circle_filled(lamp.center(), 5.0, color);
    response.on_hover_text(format!("{description}\n{}", directory.display()));
}

/// A round button that fits into the end of the dock.
fn round(ui: &mut Ui, icon: &str, label: &str) -> egui::Response {
    let button = egui::Button::new(icon).corner_radius(22);
    let response = ui
        .add(button.min_size(vec2(44.0, 44.0)))
        .on_hover_text(label);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));
    response
}

fn end_session(ui: &mut Ui) -> bool {
    let text = RichText::new("End session").color(theme::INK);
    let button = egui::Button::new(text).fill(theme::RED);
    ui.add(button.min_size(vec2(112.0, 36.0))).clicked()
}

fn clock(elapsed: std::time::Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    format!("{}:{:04.1}", (seconds / 60.0).floor(), seconds % 60.0)
}

fn consume_fresh_key(
    input: &mut egui::InputState,
    modifiers: egui::Modifiers,
    key: egui::Key,
) -> bool {
    let fresh = input.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: event_key, modifiers: event_modifiers, pressed: true, repeat: false, .. }
            if *event_key == key && event_modifiers.matches_logically(modifiers)));
    // Consume repeats too, so another handler cannot interpret them as a fresh action.
    input.consume_key(modifiers, key);
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn next_requires_release_before_another_press() {
        let context = egui::Context::default();
        let press = |pressed: bool, repeat: bool| {
            let raw = egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::N,
                    physical_key: None,
                    pressed,
                    repeat,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            let mut advance = false;
            let _ = context.run_ui(raw, |ctx| {
                advance = ctx.input_mut(|input| {
                    consume_fresh_key(input, egui::Modifiers::NONE, egui::Key::N)
                });
            });
            advance
        };
        assert!(press(true, false));
        assert!(
            !press(true, true),
            "OS key repeat must not advance the referee"
        );
        assert!(
            !press(true, false),
            "egui must also detect an unmarked held-key repeat"
        );
        assert!(!press(false, false));
        assert!(press(true, false));
    }
}
