//! Before kick-off: the chosen field from above with both line-ups, and the match options.
use bevy_egui::egui::{
    self, Align2, Color32, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, TextStyle,
    Ui, Vec2, WidgetInfo, WidgetType, vec2,
};
use color_eyre::Result;
use egui_material_icons::icons;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use types::field_dimensions::FieldDimensions;

#[cfg(all(unix, feature = "external"))]
mod logos;

use crate::{
    BallSize, Competition, Configuration, Division, FieldConfiguration, Graphics, Paths, Profile,
    RefereeMode, TeamId, profiles,
    scene::{Quality, turf::stripe_edges},
    team, theme,
};

pub(crate) const MAX_PLAYERS: u8 = 5;

#[derive(Clone, clap::Args, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[cfg(all(unix, feature = "external"))]
    #[arg(skip)]
    pub teams: crate::team_selection::TeamSelection,
    // Retain CLI options across retries in this window. Never persist executable paths.
    #[cfg(all(unix, feature = "external"))]
    #[arg(skip)]
    #[serde(skip)]
    pub player_options: crate::team_selection::PlayerOptions,
    /// Print Nix build logs while preparing the selected teams.
    #[cfg(all(unix, feature = "external"))]
    #[arg(long, help_heading = "Match")]
    #[serde(skip)]
    pub build_log: bool,
    /// Home players (1 to 5).
    #[arg(
        long = "robots", value_name = "N", default_value_t = Self::default().robot_count,
        value_parser = clap::value_parser!(u8).range(1..=5)
    )]
    pub robot_count: u8,
    /// Opposing players (0 to 5).
    #[arg(
        long = "opponents", value_name = "N", default_value_t = Self::default().opponent_count,
        value_parser = clap::value_parser!(u8).range(0..=5)
    )]
    pub opponent_count: u8,
    /// Field location in the parameter tree.
    #[arg(long, default_value_t = Self::default().location)]
    pub location: String,
    /// Ball size. Use location for the field default.
    #[arg(long, value_enum, default_value_t)]
    pub(crate) ball: BallSize,
    /// Use the built-in referee or connect to a GameController.
    #[arg(long, value_enum, default_value_t)]
    pub(crate) referee: RefereeMode,
    #[command(flatten)]
    pub competition: Competition,
    /// Choose which estimators run on HULKs players.
    #[arg(long, value_enum, default_value_t)]
    pub(crate) profile: Profile,
    /// Record HULKs players to MCAP. Requires at least one HULKs player.
    #[arg(
        long = "record", value_name = "BOOL", action = clap::ArgAction::Set,
        num_args = 0..=1, default_missing_value = "true", default_value_t = Self::default().mcap_enabled
    )]
    pub(crate) mcap_enabled: bool,
    #[command(flatten)]
    pub(crate) graphics: Graphics,
    /// Override the robot parameter tree (default: <repository>/etc/parameters).
    #[arg(long)]
    #[serde(
        rename = "parameter_root_override",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) parameter_root: Option<PathBuf>,
    /// Override the model directory (default: <repository>/etc/neural_networks).
    #[arg(long)]
    #[serde(
        rename = "model_directory_override",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) model_directory: Option<PathBuf>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            #[cfg(all(unix, feature = "external"))]
            teams: Default::default(),
            #[cfg(all(unix, feature = "external"))]
            player_options: Default::default(),
            #[cfg(all(unix, feature = "external"))]
            build_log: false,
            parameter_root: None,
            model_directory: None,
            robot_count: 1,
            opponent_count: 0,
            location: "incheon_small".into(),
            profile: Profile::default(),
            referee: RefereeMode::default(),
            competition: Competition::default(),
            ball: BallSize::default(),
            mcap_enabled: false,
            graphics: Graphics::default(),
        }
    }
}
impl Settings {
    fn paths(&self, defaults: &Paths) -> Paths {
        let mut paths = defaults.clone();
        if let Some(root) = &self.parameter_root {
            paths.parameter_root.clone_from(root);
        }
        if let Some(models) = &self.model_directory {
            paths.model_directory.clone_from(models);
        }
        paths
    }

    /// Resolve capabilities from the active slots without provisioning any team.
    pub fn hulk_players(&self) -> u8 {
        #[cfg(all(unix, feature = "external"))]
        {
            use crate::team_selection::TeamChoice;
            let mut players = 0;
            for (team, choice, count) in [
                (TeamId::Hulks, self.teams.home, self.robot_count),
                (TeamId::Opponents, self.teams.away, self.opponent_count),
            ] {
                if choice == TeamChoice::Hulks {
                    players += count - self.player_options.custom_count(team, count);
                }
            }
            players
        }
        #[cfg(not(all(unix, feature = "external")))]
        {
            self.robot_count + self.opponent_count
        }
    }

    pub fn configuration(&self, defaults: &Paths, router: Option<String>) -> Result<Configuration> {
        let paths = self.paths(defaults);
        let field = FieldConfiguration::load(&paths, &self.location)?.with_ball(self.ball);
        field
            .validate()
            .map_err(|error| color_eyre::eyre::eyre!(error))?;
        Ok(Configuration {
            paths,
            robot_count: self.robot_count,
            opponent_count: self.opponent_count,
            location: self.location.clone(),
            field,
            router,
            profile: self.profile,
            referee: self.referee,
            competition: self.competition,
            mcap_enabled: Some(self.mcap_enabled && self.hulk_players() > 0),
        })
    }

    fn path() -> Option<PathBuf> {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|dir| dir.join("hulks/simulator.json"))
    }

    fn load_from(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn load() -> Option<Self> {
        let path = Self::path()?;
        Self::load_from(&path)
            .inspect_err(|error| {
                eprintln!(
                    "Warning: could not read simulator settings at {}: {error}",
                    path.display()
                );
            })
            .ok()
    }

    pub fn restore_setup(&mut self, matches: &clap::ArgMatches) {
        if let Some(saved) = Self::load() {
            self.restore(saved, matches);
        }
    }

    pub(crate) fn save_graphics(graphics: Graphics) {
        // A graphics change during --start must not replace the saved match setup.
        if let Some(mut settings) = Self::load() {
            settings.graphics = graphics;
            settings.save();
        }
    }

    // Only the interactive setup remembers previous choices. Explicit flags always win,
    // including values equal to the default (e.g. --record false).
    fn restore(&mut self, saved: Self, matches: &clap::ArgMatches) {
        let omitted =
            |id| matches.value_source(id) == Some(clap::parser::ValueSource::DefaultValue);
        #[cfg(all(unix, feature = "external"))]
        {
            self.teams = saved.teams;
        }
        if omitted("robot_count") {
            self.robot_count = saved.robot_count;
        }
        if omitted("opponent_count") {
            self.opponent_count = saved.opponent_count;
        }
        if omitted("location") {
            self.location = saved.location;
        }
        if omitted("profile") {
            self.profile = saved.profile;
        }
        if omitted("referee") {
            self.referee = saved.referee;
        }
        if omitted("division") {
            self.competition.division = saved.competition.division;
        }
        if omitted("advanced") {
            self.competition.advanced = saved.competition.advanced;
        }
        if omitted("ball") {
            self.ball = saved.ball;
        }
        if omitted("mcap_enabled") {
            self.mcap_enabled = saved.mcap_enabled;
        }
        if omitted("quality") {
            self.graphics.quality = saved.graphics.quality;
        }
        if omitted("stadium") {
            self.graphics.stadium = saved.graphics.stadium;
        }
        if self.parameter_root.is_none() {
            self.parameter_root = saved.parameter_root;
        }
        if self.model_directory.is_none() {
            self.model_directory = saved.model_directory;
        }
    }

    pub(crate) fn save(&self) {
        if let Some(path) = Self::path()
            && let Err(error) = self.save_to(&path)
        {
            eprintln!(
                "Warning: could not save simulator settings at {}: {error}",
                path.display()
            );
        }
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    fn count(&mut self, team: TeamId) -> &mut u8 {
        match team {
            TeamId::Hulks => &mut self.robot_count,
            TeamId::Opponents => &mut self.opponent_count,
        }
    }
}

/// The first home player is selected at match startup.
fn minimum(team: TeamId) -> u8 {
    match team {
        TeamId::Hulks => 1,
        TeamId::Opponents => 0,
    }
}

/// Every location with its field, loaded once instead of every frame.
struct Locations {
    parameter_root: Option<PathBuf>,
    fields: Result<Vec<(String, Result<FieldConfiguration>)>>,
}
impl Locations {
    fn load(settings: &Settings, defaults: &Paths) -> Self {
        let paths = settings.paths(defaults);
        let load = |name: String| {
            let field = FieldConfiguration::load(&paths, &name);
            (name, field)
        };
        Self {
            parameter_root: settings.parameter_root.clone(),
            fields: FieldConfiguration::locations(&paths.parameter_root)
                .map(|names| names.into_iter().map(load).collect()),
        }
    }

    fn field(&self, location: &str) -> Result<&FieldConfiguration, String> {
        let text = |error| format!("{error:#}");
        let mut fields = self.fields.as_ref().map_err(text)?.iter();
        let (_, field) = fields
            .find(|(name, _)| name == location)
            .ok_or("No such location")?;
        field.as_ref().map_err(text)
    }
}

/// Work that the next start has to wait for.
#[derive(Clone, Copy, PartialEq)]
pub enum Busy {
    Starting,
    Saving,
}

pub struct Setup {
    pub(crate) settings: Settings,
    pub(crate) defaults: Paths,
    locations: Option<Locations>,
    #[cfg(all(unix, feature = "external"))]
    logos: logos::TeamLogos,
    /// Heights of the floating bars in the last frame; the pitch fills the space between.
    bars: [f32; 2],
}
impl Setup {
    pub fn new(settings: Settings, defaults: Paths) -> Self {
        Self {
            defaults,
            settings,
            locations: None,
            #[cfg(all(unix, feature = "external"))]
            logos: Default::default(),
            bars: [44.0, 78.0],
        }
    }

    /// Returns whether to start. A starting match also blocks the options.
    pub fn ui(&mut self, ui: &mut Ui, busy: Option<Busy>, error: &mut Option<String>) -> bool {
        let bounds = ui.available_rect_before_wrap();
        let open = busy != Some(Busy::Starting);
        ui.painter()
            .rect_filled(bounds, 0.0, Color32::from_rgb(58, 60, 64));
        if busy.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        let locations = self
            .locations
            .take()
            .filter(|locations| locations.parameter_root == self.settings.parameter_root)
            .unwrap_or_else(|| Locations::load(&self.settings, &self.defaults));

        let free = Rect::from_min_max(
            bounds.min + vec2(theme::MARGIN, self.bars[0] + 2.0 * theme::MARGIN),
            bounds.max - vec2(theme::MARGIN, self.bars[1] + 2.0 * theme::MARGIN),
        );
        match locations.field(&self.settings.location) {
            Ok(field) if free.is_positive() => {
                pitch(ui, free, field, &mut self.settings, open);
            }
            Ok(_) => {}
            Err(message) => {
                let text = format!("{}\n{message}", self.settings.location);
                centered(ui, free.center(), text, TextStyle::Body, theme::MUTED);
            }
        }
        self.locations = Some(locations);

        let top = theme::floating(ui, "line_up", bounds, Align2::CENTER_TOP, |ui| {
            ui.add_enabled_ui(open, |ui| self.line_up(ui, bounds.width() < theme::COMPACT));
        });
        let bottom = theme::floating(ui, "options", bounds, Align2::CENTER_BOTTOM, |ui| {
            let width = bounds.width() - 2.0 * (theme::MARGIN + 8.0);
            let glass = theme::glass();
            glass.show(ui, |ui| self.options(ui, width, busy)).inner
        });
        self.bars = [&top.response, &bottom.response].map(|bar| bar.rect.height());
        if let Some(message) = error {
            let anchor = Align2::CENTER_CENTER;
            let show = |ui: &mut Ui| theme::error(ui, message);
            if theme::floating(ui, "setup_error", bounds, anchor, show).inner {
                *error = None;
            }
        }
        bottom.inner
    }

    /// The fixture with a stepper for each team's size.
    fn line_up(&mut self, ui: &mut Ui, compact: bool) {
        ui.spacing_mut().interact_size.y = 44.0;
        ui.horizontal(|ui| {
            stepper(ui, TeamId::Hulks, &mut self.settings.robot_count);
            let [home, away] = [self.settings.robot_count, self.settings.opponent_count];
            #[cfg(all(unix, feature = "external"))]
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let width = if compact { 144.0 } else { 190.0 };
                self.team_picker(ui, TeamId::Hulks, width);
                let (score, _) = ui.allocate_exact_size(
                    vec2(if compact { 72.0 } else { 90.0 }, 44.0),
                    Sense::hover(),
                );
                ui.painter().rect_filled(score, 0, theme::CHALK);
                ui.painter().text(
                    score.center(),
                    Align2::CENTER_CENTER,
                    format!("{home} v {away}"),
                    theme::display(32.0),
                    theme::INK,
                );
                self.team_picker(ui, TeamId::Opponents, width);
            });
            #[cfg(not(all(unix, feature = "external")))]
            theme::fixture(
                ui,
                &format!("{home} v {away}"),
                None,
                crate::TeamNames::default().labels(compact),
            );
            stepper(ui, TeamId::Opponents, &mut self.settings.opponent_count);
        });
    }

    #[cfg(all(unix, feature = "external"))]
    fn team_picker(&mut self, ui: &mut Ui, side: TeamId, width: f32) {
        use crate::team_selection::TeamChoice;

        let logos = &mut self.logos;
        let settings = &mut self.settings;
        let (title, team, count, west, east) = match side {
            TeamId::Hulks => (
                "Home team",
                &mut settings.teams.home,
                settings.robot_count,
                10,
                0,
            ),
            TeamId::Opponents => (
                "Away team",
                &mut settings.teams.away,
                settings.opponent_count,
                0,
                10,
            ),
        };
        let empty = count == 0;
        let custom = settings.player_options.custom_label(side, count);
        let current = if empty {
            "No team"
        } else {
            custom.unwrap_or(team.name())
        };
        let (rect, response) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
        let color = theme::team_color(side);
        let color = if response.hovered() || response.has_focus() || open {
            color.lerp_to_gamma(theme::CHALK, 0.12)
        } else {
            color
        };
        let corners = egui::CornerRadius {
            nw: west,
            sw: west,
            ne: east,
            se: east,
        };
        ui.painter().rect_filled(rect, corners, color);
        let mut label_rect = rect;
        label_rect.max.x -= 30.0;
        label_rect.min.x += 10.0;
        if !empty
            && custom.is_none()
            && let Some(texture) = logos.get(ui, *team, 32.0)
        {
            let logo =
                Rect::from_center_size(rect.left_center() + vec2(24.0, 0.0), Vec2::splat(32.0));
            theme::logo(ui, texture, logo);
            label_rect.min.x = logo.right() + 6.0;
        }
        let name = current.to_uppercase();
        let size = 23.0;
        let label = ui
            .painter()
            .layout_no_wrap(name.clone(), theme::display(size), theme::CHALK);
        let scale = (label_rect.width() / label.size().x).min(1.0);
        ui.painter().text(
            label_rect.center(),
            Align2::CENTER_CENTER,
            name,
            theme::display(size * scale),
            theme::CHALK,
        );
        ui.painter().text(
            rect.right_center() - vec2(17.0, 0.0),
            Align2::CENTER_CENTER,
            icons::ICON_KEYBOARD_ARROW_DOWN.codepoint,
            TextStyle::Body.resolve(ui.style()),
            theme::CHALK,
        );
        response.widget_info(|| {
            WidgetInfo::labeled(
                WidgetType::ComboBox,
                ui.is_enabled(),
                format!("{title}: {current}"),
            )
        });
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(title);
        menu(&response, 240.0, true, |ui| {
            ui.label(theme::heading(title));
            if custom.is_some() {
                ui.weak("Command-line players keep their slots. Your choice applies to the remaining players.");
            }
            for &choice in <TeamChoice as clap::ValueEnum>::value_variants() {
                let detail = if choice == TeamChoice::Hulks {
                    "In process"
                } else {
                    "External"
                };
                let logo = logos.get(ui, choice, 24.0);
                let option = theme::choice_with_logo(
                    ui,
                    !empty && *team == choice,
                    choice.name(),
                    detail,
                    logo,
                );
                if choice != TeamChoice::Hulks {
                    option
                        .clone()
                        .on_hover_text("The first match downloads and builds this team.");
                }
                if option.clicked() {
                    *team = choice;
                    if empty {
                        settings.opponent_count = settings.robot_count;
                    }
                }
            }
            if side == TeamId::Opponents
                && theme::choice(ui, empty, "No team", "Empty goal").clicked()
            {
                settings.opponent_count = 0;
                *team = TeamChoice::Hulks;
            }
        });
    }

    /// The match options and the start button, in cells whose size does not depend on their
    /// content.
    fn options(&mut self, ui: &mut Ui, width: f32, busy: Option<Busy>) -> bool {
        const GAP: f32 = 6.0;
        let columns = [6.0, 3.0]
            .into_iter()
            .find(|columns| width >= columns * (116.0 + GAP))
            .unwrap_or(2.0);
        let cell = (width - (columns - 1.0) * GAP) / columns;
        let cell = vec2(cell.min(158.0).floor(), 62.0);
        // The spare point keeps rounding from wrapping the last column.
        ui.set_width(columns * (cell.x + GAP) - GAP + 1.0);
        let settings = &mut self.settings;
        let locations = self.locations.as_mut().unwrap();
        let (size, radius) = match locations.field(&settings.location) {
            Ok(field) => (dimensions(field), Some(field.dimensions.ball_radius)),
            Err(_) => ("No such field".to_owned(), None),
        };
        let diameter = |radius: Option<f32>| {
            radius.map_or_else(String::new, |radius| format!("{:.1} cm", radius * 200.0))
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(GAP);
            if busy == Some(Busy::Starting) {
                ui.disable();
            }
            let (value, detail) = match settings.referee {
                RefereeMode::External => ("External", "GameController".to_owned()),
                RefereeMode::Automatic => ("Automatic", settings.competition.label()),
            };
            let referee = option(ui, cell, "Referee", value, &detail);
            menu(&referee, 300.0, false, |ui| referee_options(ui, settings));

            let field = option(ui, cell, "Field", &settings.location, &size);
            if field.clicked() {
                // Offer locations that were added or changed meanwhile.
                *locations = Locations::load(settings, &self.defaults);
            }
            menu(&field, 240.0, false, |ui| {
                settings.graphics.ui(ui);
                ui.separator();
                ui.weak("Location");
                match &locations.fields {
                    Ok(fields) => {
                        for (location, field) in fields {
                            let size = field
                                .as_ref()
                                .map_or_else(|_| "Invalid".to_owned(), dimensions);
                            if theme::choice(ui, settings.location == *location, location, &size)
                                .clicked()
                            {
                                settings.location.clone_from(location);
                                ui.close();
                            }
                        }
                    }
                    Err(error) => {
                        ui.colored_label(theme::RED, format!("{error:#}"));
                    }
                }
            });

            let size = |ball: BallSize| diameter(ball.radius().or(radius));
            let (value, detail) = (settings.ball.label(), size(settings.ball));
            let ball = option(ui, cell, "Ball", value, &detail);
            menu(&ball, 240.0, true, |ui| {
                for ball in BallSize::ALL {
                    if theme::choice(ui, settings.ball == ball, ball.label(), &size(ball))
                        .on_hover_text(ball.division().unwrap_or("The ball of the chosen field"))
                        .clicked()
                    {
                        settings.ball = ball;
                    }
                }
            });

            let native = settings.hulk_players();
            let mixed = native < settings.robot_count + settings.opponent_count;
            if native == 0 {
                ui.add_enabled_ui(false, |ui| {
                    option(ui, cell, "Profile", "Unavailable", "HULKs only")
                });
            } else {
                let nodes = format!("{} nodes", settings.profile.nodes().count());
                let detail = if mixed { "HULKs only" } else { &nodes };
                let profile = option(ui, cell, "Profile", settings.profile.summary(), detail);
                menu(&profile, 300.0, false, |ui| {
                    profile_options(ui, &mut settings.profile)
                });
            }

            // The parameter directory still applies to all-external matches.
            let (title, value, detail) = if native == 0 {
                ("Parameters", "Paths", "No MCAP")
            } else {
                let (value, detail) = if settings.mcap_enabled {
                    ("MCAP", "Every robot")
                } else {
                    ("Logs only", "No replay")
                };
                (
                    "Recording",
                    value,
                    if mixed { "HULKs only" } else { detail },
                )
            };
            let recording = option(ui, cell, title, value, detail);
            menu(&recording, 330.0, false, |ui| {
                recording_options(ui, settings, &self.defaults)
            });

            let icon = icons::ICON_PLAY_ARROW.codepoint;
            let (label, text) = match busy {
                Some(Busy::Starting) => ("Starting…", "Starting…".to_owned()),
                Some(Busy::Saving) => ("Saving…", "Saving…".to_owned()),
                None if cell.x < 140.0 => ("Start match", format!("{icon} Start")),
                None => ("Start match", theme::icon_label(icon, "Start match", false)),
            };
            if busy.is_some() {
                ui.disable();
            }
            let text = RichText::new(text).font(theme::display(22.0));
            theme::primary(ui, text, label, cell, 8).clicked()
        })
        .inner
    }
}

/// Every phase takes the same space, and the build output opens below the buttons, so that
/// nothing moves below the pointer.
#[cfg(all(unix, feature = "external"))]
pub(crate) fn preparing_team(
    ui: &Ui,
    progress: &crate::team_selection::BuildProgress,
    cancelling: bool,
) -> bool {
    use egui::{Align, Layout, collapsing_header::CollapsingState};

    const PADDING: i8 = 18;
    let id = ui.id().with("build_output");
    let bounds = ui.max_rect().shrink(theme::MARGIN);
    // The height without the output. Small windows move the dialog up to leave space for it.
    let height = ui.data(|data| data.get_temp(id)).unwrap_or(210.0_f32);
    let short = bounds.height() < height + 80.0;
    let top = ((bounds.height() - height) / 2.0)
        .min(bounds.height() - height - 120.0)
        .max(0.0);
    let space = (bounds.height() - top - height - ui.spacing().item_spacing.y).clamp(80.0, 200.0);

    let show = |ui: &mut Ui| {
        ui.set_width((bounds.width() - 2.0 * f32::from(PADDING) - 2.0).clamp(200.0, 400.0));
        let teams = if progress.queue.len() > 1 {
            "Preparing teams"
        } else {
            "Preparing team"
        };
        ui.label(RichText::new(teams).font(theme::display(24.0)));
        for &team in &progress.queue {
            let active = team == progress.team;
            ui.horizontal(|ui| {
                if team > progress.team {
                    ui.weak(team.name());
                } else {
                    ui.label(team.name());
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if team < progress.team {
                        ui.colored_label(theme::GREEN, "Ready");
                    } else if !active {
                        ui.weak("Queued");
                    } else {
                        let seconds = progress.started.elapsed().as_secs();
                        let elapsed = format!("{:02}:{:02}", seconds / 60, seconds % 60);
                        theme::digits(ui, &elapsed, 17.0, theme::MUTED);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add_space(4.0);
                            let phase = RichText::new(progress.phase).weak();
                            ui.add(egui::Label::new(phase).truncate());
                        });
                    }
                });
            });
            if active {
                build_track(ui, progress.steps);
                ui.horizontal(|ui| {
                    ui.set_min_height(22.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some((done, total)) = progress.steps {
                            let percentage = format!("{:.0}%", done as f64 * 100.0 / total as f64);
                            theme::digits(ui, &percentage, 17.0, theme::CHALK);
                            theme::digits(ui, &format!("{done}/{total}"), 17.0, theme::MUTED);
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let detail = RichText::new(&progress.detail).weak();
                            ui.add(egui::Label::new(detail).truncate());
                        });
                    });
                });
            }
        }
        ui.add_space(4.0);

        let mut output = CollapsingState::load_with_default_open(ui.ctx(), id, false);
        let cancel = ui
            .horizontal(|ui| {
                let (icon, label) = if output.is_open() {
                    (icons::ICON_KEYBOARD_ARROW_UP, "Hide build output")
                } else {
                    (icons::ICON_KEYBOARD_ARROW_DOWN, "Show build output")
                };
                let button = ui.button(theme::icon_label(icon.codepoint, "Build output", false));
                button.widget_info(|| {
                    WidgetInfo::labeled(WidgetType::CollapsingHeader, ui.is_enabled(), label)
                });
                if button.clicked() {
                    output.toggle(ui);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let labels = ["Cancel", "Cancelling…"].map(str::to_owned);
                    let font = TextStyle::Button.resolve(ui.style());
                    let width = theme::button_width(ui, &font, &labels);
                    let button = egui::Button::new(labels[usize::from(cancelling)].as_str());
                    ui.add_enabled(!cancelling, button.min_size(vec2(width, 0.0)))
                        .clicked()
                })
                .inner
            })
            .inner;
        let height = ui.min_rect().height() + 2.0 * f32::from(PADDING) + 2.0;
        ui.data_mut(|data| data.insert_temp(id, height));

        output.show_body_unindented(ui, |ui| {
            let margin = 10.0;
            egui::Frame::new()
                .fill(Color32::BLACK)
                .corner_radius(8)
                .inner_margin(margin)
                .show(ui, |ui| {
                    // The dialog otherwise limits its content to its previous height.
                    ui.set_height((space - 2.0 * margin).max(0.0));
                    egui::ScrollArea::vertical()
                        .min_scrolled_height(0.0)
                        .auto_shrink(false)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            let text = RichText::new(progress.output.trim_end());
                            let text = text.monospace().size(12.0).color(theme::MUTED);
                            ui.add(egui::Label::new(text).wrap().selectable(true));
                        });
                });
        });
        cancel
    };
    theme::floating_inset(
        ui,
        "preparing_team",
        ui.max_rect(),
        Align2::CENTER_TOP,
        vec2(0.0, top),
        |ui| {
            // Opaque, as the options lie below the dialog in small windows.
            let glass = theme::glass().fill(theme::INK).inner_margin(PADDING);
            if short {
                egui::ScrollArea::vertical()
                    .max_height(bounds.height())
                    .show(ui, |ui| glass.show(ui, show).inner)
                    .inner
            } else {
                glass.show(ui, show).inner
            }
        },
    )
    .inner
}

/// The finished share of the build, or a moving segment while the number of steps is unknown.
#[cfg(all(unix, feature = "external"))]
fn build_track(ui: &mut Ui, steps: Option<(u64, u64)>) {
    let size = vec2(ui.available_width(), 6.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let (from, to) = if let Some((done, total)) = steps {
        (0.0, done as f32 / total as f32)
    } else {
        ui.ctx().request_repaint();
        let from = ui.input(|input| input.time % 1.6 / 1.6) as f32 * 1.25 - 0.25;
        (from.max(0.0), (from + 0.25).min(1.0))
    };
    let bar = Rect::from_x_y_ranges(
        rect.left() + from * rect.width()..=rect.left() + to * rect.width(),
        rect.y_range(),
    );
    ui.painter()
        .rect_filled(rect, 3.0, Color32::from_white_alpha(30));
    ui.painter().rect_filled(bar, 3.0, theme::GREEN);
    response.widget_info(|| {
        let mut info = WidgetInfo::new(WidgetType::ProgressIndicator);
        info.value = steps.map(|(done, total)| done as f64 * 100.0 / total as f64);
        info
    });
}

fn dimensions(field: &FieldConfiguration) -> String {
    let meters = |value: f32| (value * 100.0).round() / 100.0;
    let FieldDimensions { length, width, .. } = field.dimensions;
    format!("{} × {} m", meters(length), meters(width))
}

/// How many players per team the referee admits; the others start as substitutes.
fn admitted(settings: &Settings) -> u8 {
    match settings.referee {
        RefereeMode::Automatic => settings.competition.players(),
        RefereeMode::External => MAX_PLAYERS,
    }
}

fn stepper(ui: &mut Ui, team: TeamId, count: &mut u8) {
    let name = match team {
        TeamId::Hulks => "home players",
        TeamId::Opponents => "away players",
    };
    let current = *count;
    for (icon, verb, enabled, next) in [
        (
            icons::ICON_REMOVE,
            "Fewer",
            current > minimum(team),
            current.saturating_sub(1),
        ),
        (icons::ICON_ADD, "More", current < MAX_PLAYERS, current + 1),
    ] {
        let button = egui::Button::new(icon.codepoint)
            .fill(theme::INK.gamma_multiply(0.86))
            .min_size(vec2(34.0, 44.0));
        let label = format!("{verb} {name}");
        let response = ui.add_enabled(enabled, button).on_hover_text(&label);
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, &label));
        if response.clicked() {
            *count = next;
        }
    }
}

/// A match option showing its current value.
fn option(ui: &mut Ui, size: Vec2, title: &str, value: &str, detail: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
    let visuals = if open {
        &ui.visuals().widgets.open
    } else {
        ui.style().interact(&response)
    };
    ui.painter().rect_filled(rect, 8.0, visuals.weak_bg_fill);
    let small = TextStyle::Small.resolve(ui.style());
    let heading = title.to_uppercase();
    for (y, text, font, color) in [
        (6.0, heading.as_str(), theme::display(13.0), theme::MUTED),
        (20.0, value, theme::display(20.0), theme::CHALK),
        (43.0, detail, small, theme::MUTED),
    ] {
        let position = rect.min + vec2(10.0, y);
        theme::line(ui, position, text, font, color, size.x - 20.0);
    }
    let label = format!("{title}: {value}");
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), &label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The choices of an option, above it. Their height must not depend on the selection, or the
/// menu would move below the pointer.
fn menu(option: &Response, width: f32, close: bool, choices: impl FnOnce(&mut Ui)) {
    egui::Popup::menu(option)
        .align(egui::RectAlign::TOP_START)
        .align_alternatives(&[egui::RectAlign::TOP_END, egui::RectAlign::BOTTOM_START])
        .gap(14.0)
        .width(width)
        .close_behavior(if close {
            egui::PopupCloseBehavior::CloseOnClick
        } else {
            egui::PopupCloseBehavior::CloseOnClickOutside
        })
        .show(|ui| {
            ui.set_width(width);
            // Menus otherwise shrink their buttons' padding.
            ui.spacing_mut().button_padding = vec2(8.0, 6.0);
            ui.spacing_mut().item_spacing.y = 4.0;
            // Areas are otherwise at most 400 points high.
            ui.set_max_height(ui.ctx().content_rect().height() * 0.7);
            egui::ScrollArea::vertical().show(ui, choices);
        });
}

impl Graphics {
    pub(crate) fn ui(&mut self, ui: &mut Ui) {
        ui.weak("Graphics");
        ui.radio_value(&mut self.quality, Quality::Full, "Full")
            .on_hover_text("Full resolution, 3D grass and detailed shadows.");
        ui.radio_value(&mut self.quality, Quality::Reduced, "Reduced")
            .on_hover_text("Lower resolution, flat grass, simpler shadows and half the crowd.");
        ui.checkbox(&mut self.stadium, "Show stadium")
            .on_hover_text("Show the stands, crowd and sky around the field.");
    }
}

fn referee_options(ui: &mut Ui, settings: &mut Settings) {
    ui.label(theme::heading("Referee"));
    theme::segments(
        ui,
        &mut settings.referee,
        [
            (RefereeMode::External, "GameController".to_owned()),
            (RefereeMode::Automatic, "Automatic".to_owned()),
        ],
    );
    let automatic = settings.referee == RefereeMode::Automatic;
    let competition = &mut settings.competition;
    ui.add_enabled_ui(automatic, |ui| {
        ui.add_space(6.0);
        ui.label(theme::heading("Division"));
        theme::segments(
            ui,
            &mut competition.division,
            Division::ALL.map(|division| (division, division.label().to_owned())),
        );
        let levels = [(false, "Foundation"), (true, "Advanced")].map(|(advanced, label)| {
            let players = Competition {
                advanced,
                ..*competition
            }
            .players();
            (advanced, format!("{label}, {players} v {players}"))
        });
        theme::segments(ui, &mut competition.advanced, levels);
    });
}

fn recording_options(ui: &mut Ui, settings: &mut Settings, defaults: &Paths) {
    let available = settings.hulk_players() > 0;
    let mut enabled = available && settings.mcap_enabled;
    ui.add_enabled_ui(available, |ui| {
        theme::toggle(ui, &mut enabled, "Record HULKs players to MCAP")
            .on_hover_text("Record HULKs topics for replay. Without it, simulation runs faster.");
    });
    if available {
        settings.mcap_enabled = enabled;
    }
    for (label, path, default, enabled) in [
        (
            "Parameters",
            &mut settings.parameter_root,
            &defaults.parameter_root,
            true,
        ),
        (
            "Motion models",
            &mut settings.model_directory,
            &defaults.model_directory,
            available,
        ),
    ] {
        ui.add_space(4.0);
        ui.add_enabled_ui(enabled, |ui| {
            ui.label(theme::heading(label));
            let mut text = path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            let edit = egui::TextEdit::singleline(&mut text)
                .hint_text(default.display().to_string())
                .desired_width(f32::INFINITY)
                .min_size(vec2(0.0, ui.spacing().interact_size.y))
                .margin(egui::Margin::symmetric(8, 6));
            if ui.add(edit).changed() {
                *path = (!text.is_empty()).then(|| text.into());
            }
        });
    }
}

/// The estimators as switches, each with the nodes that it launches for every robot.
fn profile_options(ui: &mut Ui, profile: &mut Profile) {
    ui.label(theme::heading("Robots estimate"));
    let mut estimators = profile.estimators();
    let [ball, body, position] = [
        &mut estimators.filtering,
        &mut estimators.body_state,
        &mut estimators.localization,
    ];
    for (on, label, nodes) in [
        (ball, "Ball and obstacles", profiles::FILTERING),
        (body, "Body and odometry", profiles::BODY_STATE),
        (position, "Position on the field", profiles::LOCALIZATION),
    ] {
        theme::toggle(ui, on, label)
            .on_hover_text("When off, the simulator supplies exact values instead.");
        // The names keep their place, so that switching moves nothing.
        let color = if *on { theme::CHALK } else { theme::MUTED };
        let names: Vec<_> = nodes.iter().map(|node| node.name).collect();
        let names = RichText::new(names.join(", ")).small().color(color);
        ui.add_space(-8.0);
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(10, 0))
            .show(ui, |ui| {
                // Menus justify their content.
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.label(names)
                });
            });
        ui.add_space(6.0);
    }
    *profile = Profile::from_estimators(estimators);

    let count = profiles::COMMON.len() + profiles::NETWORK.len();
    let info = icons::ICON_INFO.codepoint;
    theme::fact(ui, "Always running", &format!("{count} nodes  {info}")).on_hover_ui(|ui| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 20.0;
            for (title, nodes) in [
                ("Behavior, motion and inputs", profiles::COMMON),
                ("Communication", profiles::NETWORK),
            ] {
                ui.vertical(|ui| {
                    ui.label(theme::heading(title));
                    for node in nodes {
                        ui.label(RichText::new(node.name).small());
                    }
                });
            }
        });
    });
}

/// The field from above with the spawn slots of both teams. Clicking a slot sets how many
/// players start; clicking the last player removes it.
fn pitch(
    ui: &mut Ui,
    free: Rect,
    field: &FieldConfiguration,
    settings: &mut Settings,
    enabled: bool,
) {
    let dimensions = &field.dimensions;
    let goal_depth = dimensions.goal_depth;
    // Grass around the lines, as far as goals and players need it.
    let verge = vec2(dimensions.border_strip_width.max(goal_depth + 0.4), 1.1);
    let extent = vec2(dimensions.length, dimensions.width) + 2.0 * verge;
    let scale = (free.size() / extent).min_elem();
    let rect = Rect::from_center_size(free.center(), extent * scale);
    let at = |x: f32, y: f32| rect.center() + vec2(x, -y) * scale;
    let area = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_two_pos(at(x0, y0), at(x1, y1));
    let painter = ui.painter().clone();
    let width = (dimensions.line_width * scale).max(1.0);
    let line = Stroke::new(width, theme::CHALK.gamma_multiply(0.9));
    let (half_length, half_width) = (dimensions.length / 2.0, dimensions.width / 2.0);

    let round = verge.min_elem() * scale;
    let kerb = Stroke::new(3.0, Color32::from_gray(150));
    painter.rect_stroke(rect, round, kerb, StrokeKind::Outside);
    painter.rect_filled(rect, round, Color32::from_rgb(38, 100, 54));
    let mut stripes = stripe_edges(dimensions);
    stripes.push(half_length + verge.x);
    for (index, stripe) in stripes.windows(2).enumerate() {
        // Shades alternate across the halfway line, so each one is light in only one half.
        let side = if index % 2 == 0 { 1.0 } else { -1.0 };
        let edge = half_width + verge.y;
        let stripe = area(side * stripe[0], -edge, side * stripe[1], edge);
        // Clipping the whole lawn keeps its round corners.
        painter
            .with_clip_rect(stripe.intersect(painter.clip_rect()))
            .rect_filled(rect, round, Color32::from_rgb(46, 114, 62));
    }
    let boundary = area(-half_length, -half_width, half_length, half_width);
    painter.rect_stroke(boundary, 0, line, StrokeKind::Middle);
    painter.line_segment([at(0.0, -half_width), at(0.0, half_width)], line);
    let circle = dimensions.center_circle_diameter / 2.0 * scale;
    painter.circle_stroke(at(0.0, 0.0), circle, line);
    let ball = (dimensions.ball_radius * scale).max(3.0);
    painter.circle_filled(at(0.0, 0.0), ball, theme::CHALK);
    let inside = painter.with_clip_rect(boundary.intersect(painter.clip_rect()));
    for sign in [-1.0, 1.0] {
        // Points relative to the middle of this goal line, towards the center.
        let from_goal = |x: f32, y: f32| at(sign * (half_length - x), y);
        let area = |x0, y0, x1, y1| Rect::from_two_pos(from_goal(x0, y0), from_goal(x1, y1));
        for (length, width) in [
            (
                dimensions.penalty_area_length,
                dimensions.penalty_area_width,
            ),
            (
                dimensions.goal_box_area_length,
                dimensions.goal_box_area_width,
            ),
        ] {
            let area = area(0.0, -width / 2.0, length, width / 2.0);
            painter.rect_stroke(area, 0, line, StrokeKind::Middle);
        }
        let marker = (dimensions.penalty_marker_size / 2.0 * scale).max(1.5);
        let position = from_goal(dimensions.penalty_marker_distance, 0.0);
        painter.circle_filled(position, marker, theme::CHALK);
        for y in [-half_width, half_width] {
            let radius = dimensions.corner_arc_radius * scale - line.width / 2.0;
            inside.circle_stroke(from_goal(0.0, y), radius, line);
        }
        let half_goal = dimensions.goal_inner_width / 2.0;
        let net = Stroke::new(1.0, theme::CHALK.gamma_multiply(0.35));
        for step in 1..12 {
            let y = half_goal * (step as f32 / 6.0 - 1.0);
            painter.line_segment([from_goal(0.0, y), from_goal(-goal_depth, y)], net);
        }
        for step in 1..4 {
            let x = -goal_depth * step as f32 / 4.0;
            painter.line_segment([from_goal(x, -half_goal), from_goal(x, half_goal)], net);
        }
        let frame = Stroke::new(line.width.max(2.0), theme::CHALK);
        let goal = area(0.0, -half_goal, -goal_depth, half_goal);
        painter.rect_stroke(goal, 2, frame, StrokeKind::Middle);
    }

    let admitted = admitted(settings);
    if settings.robot_count.max(settings.opponent_count) > admitted {
        let text = format!("Only {admitted} per team may play. The others start on the bench.");
        let position = at(0.0, half_width + verge.y / 2.0);
        centered(ui, position, text, TextStyle::Small, theme::AMBER);
    }
    let size = (0.62 * scale).clamp(20.0, 38.0);
    for team in TeamId::ALL {
        for index in 0..MAX_PLAYERS {
            let pose =
                team::on_field_side(team::spawn_pose(dimensions, index), team.default_away());
            let center = at(pose.translation.x, -pose.translation.z);
            let count = settings.count(team);
            let color = (index < *count).then(|| {
                let bench = if index >= admitted { 0.55 } else { 0.0 };
                theme::team_color(team).lerp_to_gamma(theme::INK, bench)
            });
            let response = slot(ui, center, size, (team, index + 1), color, enabled);
            if response.clicked() {
                let removes = index + 1 == *count;
                *count = (index + u8::from(!removes)).max(minimum(team));
            }
        }
    }
}

fn centered(ui: &Ui, position: Pos2, text: String, style: TextStyle, color: Color32) {
    let font = style.resolve(ui.style());
    ui.painter()
        .text(position, Align2::CENTER_CENTER, text, font, color);
}

/// A player's place, filled with the jersey's `color` when it starts.
fn slot(
    ui: &mut Ui,
    center: Pos2,
    size: f32,
    (team, number): (TeamId, u8),
    color: Option<Color32>,
    enabled: bool,
) -> Response {
    let mut rect = Rect::from_center_size(center, Vec2::splat(size));
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, ui.id().with((team, number)), sense);
    if response.hovered() && enabled {
        rect = rect.expand(2.0);
    }
    let painter = ui.painter();
    if let Some(color) = color {
        theme::jersey_badge(painter, rect, color, &number.to_string());
    } else {
        let (fill, white) = (Color32::from_black_alpha(60), Color32::from_white_alpha);
        let edge = Stroke::new(1.0, white(90));
        painter.rect(rect.shrink(2.0), 6.0, fill, edge, StrokeKind::Inside);
        let font = theme::display(size * 0.6);
        painter.text(center, Align2::CENTER_CENTER, number, font, white(140));
    }
    if response.has_focus() {
        let focus = Stroke::new(2.0, theme::AMBER);
        painter.rect_stroke(rect, 6.0, focus, StrokeKind::Outside);
    }
    let label = format!(
        "{} player {number}",
        match team {
            TeamId::Hulks => "Home",
            TeamId::Opponents => "Away",
        }
    );
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::Checkbox, enabled, color.is_some(), &label)
    });
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        settings: Settings,
    }

    #[test]
    fn cli_and_setup_have_the_same_defaults() {
        let settings = Cli::parse_from(["simulator"]).settings;
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            serde_json::to_value(Settings::default()).unwrap()
        );
        assert_eq!(settings.referee, RefereeMode::Automatic);
        assert_eq!(settings.profile, Profile::MotionBehavior);
        assert_eq!(settings.graphics.quality, Quality::Full);
        assert!(settings.graphics.stadium);
        assert!(!settings.mcap_enabled);
    }

    #[test]
    fn explicit_defaults_override_saved_choices_but_keep_the_other_settings() {
        use clap::{CommandFactory, FromArgMatches};
        let saved = Settings {
            robot_count: 4,
            referee: RefereeMode::External,
            profile: Profile::Localization,
            graphics: Graphics {
                quality: Quality::Reduced,
                stadium: false,
            },
            mcap_enabled: true,
            competition: Competition {
                division: Division::Large,
                advanced: false,
            },
            ..Settings::default()
        };
        let matches = Cli::command().get_matches_from([
            "simulator",
            "--graphics",
            "full",
            "--profile",
            "motion-behavior",
            "--record",
            "false",
            "--advanced",
            "true",
        ]);
        let mut settings = Cli::from_arg_matches(&matches).unwrap().settings;
        settings.restore(saved, &matches);
        assert_eq!(settings.robot_count, 4);
        assert_eq!(settings.referee, RefereeMode::External);
        assert_eq!(settings.profile, Profile::MotionBehavior);
        assert_eq!(settings.graphics.quality, Quality::Full);
        assert!(!settings.graphics.stadium);
        assert!(!settings.mcap_enabled);
        assert_eq!(settings.competition.division, Division::Large);
        assert!(settings.competition.advanced);
    }

    #[test]
    fn cli_overrides_each_setup_field() {
        let settings = Cli::parse_from([
            "simulator",
            "--robots",
            "4",
            "--opponents",
            "2",
            "--location",
            "hsl_middle",
            "--referee",
            "external",
            "--division",
            "small",
            "--advanced",
            "false",
            "--ball",
            "size4",
            "--record",
            "--graphics",
            "reduced",
            "--stadium",
            "false",
            "--parameter-root",
            "parameters",
            "--model-directory",
            "models",
            "--profile",
            "body-only",
        ])
        .settings;
        assert_eq!((settings.robot_count, settings.opponent_count), (4, 2));
        assert_eq!(settings.location, "hsl_middle");
        assert_eq!(settings.referee, RefereeMode::External);
        assert_eq!(
            settings.competition,
            Competition {
                division: Division::Small,
                advanced: false
            }
        );
        assert_eq!(settings.ball, BallSize::Size4);
        assert!(settings.mcap_enabled);
        assert_eq!(settings.graphics.quality, Quality::Reduced);
        assert!(!settings.graphics.stadium);
        assert_eq!(
            settings.parameter_root.as_deref(),
            Some(Path::new("parameters"))
        );
        assert_eq!(
            settings.model_directory.as_deref(),
            Some(Path::new("models"))
        );
        assert_eq!(settings.profile, Profile::BodyOnly);
    }

    #[test]
    fn saved_setup_follows_the_active_checkout_except_for_explicit_overrides() {
        use clap::{CommandFactory, FromArgMatches};
        let checkout = tempfile::tempdir().unwrap();
        let root = checkout.path();
        assert!(Paths::discover(Some(root.to_owned())).is_err());
        std::fs::write(root.join("hulk.toml"), "").unwrap();
        let defaults = Paths::discover(Some(root.to_owned())).unwrap();
        let saved = Cli::parse_from(["simulator", "--model-directory", "saved-models"]).settings;
        let saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        let matches = Cli::command().get_matches_from(["simulator"]);
        let mut settings = Cli::from_arg_matches(&matches).unwrap().settings;
        settings.restore(saved, &matches);
        let paths = settings.paths(&defaults);
        assert_eq!(paths.parameter_root, root.join("etc/parameters"));
        assert_eq!(paths.model_directory, Path::new("saved-models"));
        assert_eq!(
            paths.robot(),
            root.join("tools/simulator/assets/k1_robot.xml")
        );

        let matches =
            Cli::command().get_matches_from(["simulator", "--model-directory", "cli-models"]);
        let mut cli = Cli::from_arg_matches(&matches).unwrap().settings;
        cli.restore(settings, &matches);
        assert_eq!(
            cli.paths(&defaults).model_directory,
            Path::new("cli-models")
        );
    }

    #[test]
    fn only_a_missing_setup_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("simulator.json");
        assert!(Settings::load_from(&path).is_ok());
        std::fs::write(&path, "invalid").unwrap();
        assert!(Settings::load_from(&path).is_err());
    }

    #[test]
    fn settings_survive_serialization() {
        for bits in 0..8 {
            let settings = Settings {
                profile: Profile::from_estimators(crate::Estimators {
                    filtering: bits & 1 != 0,
                    body_state: bits & 2 != 0,
                    localization: bits & 4 != 0,
                }),
                competition: Competition {
                    division: Division::Middle,
                    advanced: false,
                },
                ball: BallSize::Size4,
                mcap_enabled: bits & 1 != 0,
                graphics: Graphics {
                    quality: [Quality::Full, Quality::Reduced][bits % 2],
                    stadium: bits & 2 != 0,
                },
                ..Settings::default()
            };
            let value = serde_json::to_value(&settings).unwrap();
            let saved: Settings = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(saved).unwrap(), value);
        }
    }

    /// The setup screen with its latest frame.
    struct Screen {
        context: egui::Context,
        setup: Setup,
        output: egui::FullOutput,
    }
    impl Screen {
        fn new() -> Self {
            let context = egui::Context::default();
            theme::install(&context);
            context.global_style_mut(|style| style.animation_time = 0.0);
            let mut screen = Screen {
                context,
                setup: Setup::new(Settings::default(), Paths::test()),
                output: Default::default(),
            };
            for _ in 0..4 {
                screen.frame(vec![]);
            }
            screen
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 900.0))),
                events,
                ..Default::default()
            };
            self.output = self.context.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| self.setup.ui(ui, None, &mut None));
            });
        }

        #[cfg(all(unix, feature = "external"))]
        fn logos(&self) -> Vec<String> {
            let manager = self.context.tex_manager();
            let textures = manager.read();
            self.output
                .shapes
                .iter()
                .map(|shape| shape.shape.texture_id())
                .filter(|id| *id != egui::TextureId::default())
                .map(|id| textures.meta(id).unwrap().name.clone())
                .collect()
        }

        /// Where the text that starts with `label` is.
        fn position(&self, label: &str) -> Pos2 {
            let position = self
                .output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text().starts_with(label) => {
                        Some((text.galley.text() != label, text.pos))
                    }
                    _ => None,
                })
                .min_by_key(|(prefix_only, _)| *prefix_only)
                .map(|(_, pos)| pos);
            position.unwrap_or_else(|| panic!("missing {label}"))
        }

        /// Click the text that starts with `label` and settle.
        fn click(&mut self, label: &str) {
            let pos = self.position(label) + vec2(8.0, 8.0);
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            self.frame(vec![
                egui::Event::PointerMoved(pos),
                button(true),
                button(false),
            ]);
            self.frame(vec![]);
            self.frame(vec![]);
        }
    }

    #[cfg(all(unix, feature = "external"))]
    #[test]
    fn setup_selects_and_remembers_both_teams() {
        use crate::team_selection::TeamChoice;
        use clap::CommandFactory;

        let mut screen = Screen::new();
        screen.setup.settings.robot_count = 3;
        assert_eq!(screen.logos(), ["HULKs"]);
        screen.click("NO TEAM");
        assert_eq!(
            screen.logos(),
            ["HULKs", "HULKs", "B-Human", "NUbots", "RoboÉireann"]
        );
        screen.click("B-Human");
        assert_eq!(screen.logos(), ["HULKs", "B-Human"]);
        assert_eq!(screen.setup.settings.opponent_count, 3);
        screen.position("HULKs only");
        screen.setup.settings.mcap_enabled = true;
        screen.click("HULKS");
        screen.click("RoboÉireann");
        assert_eq!(screen.setup.settings.teams.home, TeamChoice::RoboEireann);
        assert_eq!(screen.logos(), ["RoboÉireann", "B-Human"]);
        screen.click("ROBOÉIREANN");
        screen.click("NUbots");
        assert_eq!(screen.logos(), ["NUbots", "B-Human"]);
        screen.click("Unavailable");
        screen.position("No MCAP");
        let saved = serde_json::to_value(&screen.setup.settings).unwrap();
        let mut restored: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(restored.teams.home, TeamChoice::Hulks);
        assert_eq!(restored.teams.away, TeamChoice::Hulks);
        restored.restore(
            serde_json::from_value(saved).unwrap(),
            &Cli::command().get_matches_from(["simulator"]),
        );
        assert_eq!(restored.teams.home, TeamChoice::Nubots);
        assert_eq!(restored.teams.away, TeamChoice::Bhuman);
        assert_eq!(restored.opponent_count, 3);
        let recording = |s: &Settings| s.configuration(&Paths::test(), None).unwrap().mcap_enabled;
        assert_eq!(recording(&restored), Some(false));
        restored.teams.home = TeamChoice::Hulks;
        assert_eq!(recording(&restored), Some(true));

        screen.setup.settings.opponent_count = 2;
        screen.click("B-HUMAN");
        screen.click("HULKs");
        assert_eq!(screen.setup.settings.opponent_count, 2);
        assert_eq!(screen.setup.settings.teams.away, TeamChoice::Hulks);
        screen.click("HULKS");
        screen.click("No team");
        assert_eq!(screen.setup.settings.opponent_count, 0);
        assert_eq!(screen.logos(), ["NUbots"]);
    }

    #[cfg(all(unix, feature = "external"))]
    #[test]
    fn setup_labels_overridden_slots_on_retry() {
        let mut screen = Screen::new();
        let id = crate::RobotId::FIRST;
        screen
            .setup
            .settings
            .player_options
            .overrides
            .insert(id, crate::ExternalPlayer::new("/bin/sh", "/"));
        screen.frame(vec![]);
        screen.click("CUSTOM");
        screen.click("B-Human");
        screen.setup.settings.robot_count = 2;
        screen.frame(vec![]);
        screen.click("MIXED");
        assert_eq!(
            screen.setup.settings.teams.home,
            crate::team_selection::TeamChoice::Bhuman
        );
    }

    #[test]
    fn choices_update_the_settings_without_moving_anything() {
        let mut screen = Screen::new();
        let bar = |screen: &Screen| {
            ["REFEREE", "FIELD", "BALL", "RECORDING"].map(|label| screen.position(label))
        };
        let before = bar(&screen);
        screen.click("FIELD");
        screen.click("Show stadium");
        assert!(!screen.setup.settings.graphics.stadium);
        assert_eq!(screen.setup.settings.graphics.quality, Quality::Full);
        screen.click("Reduced");
        assert_eq!(screen.setup.settings.graphics.quality, Quality::Reduced);
        assert!(!screen.setup.settings.graphics.stadium);
        assert_eq!(bar(&screen), before);

        // The menu stays open and in place while estimators are combined.
        screen.click("PROFILE");
        let menu = screen.position("Ball and obstacles");
        screen.click("Ball and obstacles");
        assert_eq!(screen.setup.settings.profile, Profile::Filtering);
        screen.click("Position on the field");
        assert_eq!(screen.setup.settings.profile, Profile::FilteringAndPosition);
        screen.click("Body and odometry");
        assert_eq!(screen.setup.settings.profile, Profile::Localization);
        assert_eq!(screen.position("Ball and obstacles"), menu);
        screen.position("32 nodes");
        screen.position("localization_3d");
        assert_eq!(bar(&screen), before);

        screen.click("REFEREE");
        let menu = screen.position("DIVISION");
        screen.click("GameController");
        assert_eq!(screen.setup.settings.referee, RefereeMode::External);
        screen.click("Automatic");
        screen.click("Foundation");
        assert_eq!(screen.setup.settings.referee, RefereeMode::Automatic);
        assert_eq!(screen.setup.settings.competition.players(), 3);
        assert_eq!(screen.position("DIVISION"), menu);
        assert_eq!(bar(&screen), before);

        // Slot 4 fields players 1 to 4; clicking the last player removes it again.
        screen.click("REFEREE");
        screen.click("4");
        assert_eq!(screen.setup.settings.robot_count, 4);
        screen.click("4");
        assert_eq!(screen.setup.settings.robot_count, 3);
    }
}
