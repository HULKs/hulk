use std::{num::NonZeroU32, path::PathBuf, time::Duration};

use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, parser::ValueSource};
use color_eyre::{Result, eyre::ContextCompat};
use simulator::{Division, setup::Settings};

#[cfg(all(unix, feature = "external"))]
mod lineup;
#[cfg(all(unix, feature = "external"))]
use simulator::team_selection::prepare_team;

/// Run a local soccer match with simulated K1 robots.
#[derive(Parser)]
#[command(name = "simulator", version)]
#[cfg_attr(
    all(unix, feature = "external"),
    command(after_help = "Examples:
  simulator                                             Open match setup
  simulator --vs bhuman --players 5 --field middle       Open a paused 5v5 match
  simulator --home bhuman --vs nubots --players 3 --field small --seconds 120")
)]
struct Arguments {
    /// HULK checkout. Defaults to the nearest hulk.toml or HULK_DEFAULT_ROOT.
    #[arg(long, overrides_with = "repository_root", value_name = "PATH")]
    repository_root: Option<PathBuf>,
    /// Skip setup and open a paused match. Team, player and field shortcuts imply this.
    #[arg(long, conflicts_with_all = ["headless", "seconds"])]
    start: bool,
    /// Run without a window or saved setup for 10 simulated seconds by default.
    #[arg(long)]
    headless: bool,
    /// Run for N simulated seconds without a window. Implies --headless.
    #[arg(long, value_name = "N")]
    seconds: Option<NonZeroU32>,
    /// Loopback TCP port for ROS-Z. Zero selects a free port.
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Players per side. Use --robots and --opponents for different counts.
    #[arg(long, help_heading = "Match", value_name = "N", value_parser = clap::value_parser!(u8).range(1..=5),
          conflicts_with_all = ["robot_count", "opponent_count"])]
    players: Option<u8>,
    /// Choose an HSL location and matching division. --division can override the rules.
    #[arg(long, help_heading = "Match", value_enum, conflicts_with = "location")]
    field: Option<Division>,
    #[cfg(all(unix, feature = "external"))]
    #[command(flatten, next_help_heading = "Match")]
    lineup: lineup::Lineup,
    #[command(flatten, next_help_heading = "Match settings")]
    settings: Settings,
}

impl Arguments {
    fn resolve(&mut self, matches: &ArgMatches) -> Result<()> {
        let explicit = |id| matches.value_source(id) == Some(ValueSource::CommandLine);
        self.headless |= self.seconds.is_some();
        self.start |= self.players.is_some() || self.field.is_some();
        if let Some(count) = self.players {
            self.settings.robot_count = count;
            self.settings.opponent_count = count;
        }
        if let Some(field) = self.field {
            self.settings.location = format!("hsl_{}", field.label().to_lowercase());
            if !explicit("division") {
                self.settings.competition.division = field;
            }
        }
        #[cfg(all(unix, feature = "external"))]
        {
            self.settings.teams = self.lineup.teams();
            if self.lineup.external.is_none() {
                self.settings.player_options = self.lineup.options()?;
            }
            self.headless |= self.lineup.external.is_some();
            self.start |= self.lineup.starts_match();
            if self.lineup.named() && !explicit("opponent_count") {
                self.settings.opponent_count = self.settings.robot_count;
            }
            color_eyre::eyre::ensure!(
                self.lineup.vs.is_none() || self.settings.opponent_count > 0,
                "--vs requires at least one opponent"
            );
            color_eyre::eyre::ensure!(
                !explicit("mcap_enabled")
                    || !matches.get_flag("mcap_enabled")
                    || self.settings.hulk_players() > 0,
                "--record requires at least one HULKs player"
            );
        }
        self.start &= !self.headless;
        Ok(())
    }
}

fn main() -> Result<()> {
    color_eyre::install()?;
    let matches = Arguments::command().get_matches();
    let mut args = Arguments::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    if let Err(error) = args.resolve(&matches) {
        Arguments::command()
            .error(clap::error::ErrorKind::ArgumentConflict, error)
            .exit();
    }
    let paths = simulator::Paths::discover(args.repository_root)?;
    let duration = Duration::from_secs(args.seconds.map_or(10, |n| u64::from(n.get())));
    #[cfg(all(unix, feature = "external"))]
    if let Some(executable) = &args.lineup.external {
        return simulator::run_external(
            args.settings.configuration(&paths, None)?,
            duration,
            executable,
            args.lineup.directory(),
            args.lineup.timeout(),
        );
    }

    #[cfg(all(unix, feature = "external"))]
    let roster = {
        if args.lineup.starts_match() {
            // Validate the field before downloading or building a team.
            args.settings.configuration(&paths, None)?;
        }
        args.settings
            .roster(|team| prepare_team(&paths.root, team, args.settings.build_log, None))?
    };
    #[cfg(not(all(unix, feature = "external")))]
    let roster = simulator::Roster::default();
    if args.start || args.headless {
        let [home, away] = simulator::TeamId::ALL.map(|side| roster.names.get(side));
        let mode = if args.headless {
            format!("{} s of simulation", duration.as_secs())
        } else {
            "press Space to play".into()
        };
        let opponent = match args.settings.opponent_count {
            0 => String::new(),
            count => format!(" vs {away} ({count})"),
        };
        println!(
            "{home} ({}){opponent} on {} • {mode}",
            args.settings.robot_count, args.settings.location
        );
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let router = runtime.block_on(simulator::transport::router(args.port))?;
    let endpoint = runtime
        .block_on(async { router.info().locators().await })
        .first()
        .wrap_err("The simulator router has no listening endpoint")?
        .to_string();
    if args.headless {
        let configuration = args.settings.configuration(&paths, Some(endpoint))?;
        roster.print_twix(&configuration, true)?;
        let directory = simulator::run_headless(&runtime, configuration, duration, roster)?;
        println!("Session saved in {}", directory.display());
    } else {
        // Saved teams belong to the setup screen. Opening it must never trigger a build.
        if !args.start {
            args.settings.restore_setup(&matches);
        }
        simulator::run(
            runtime.handle().clone(),
            endpoint,
            args.settings,
            paths,
            args.start.then_some(roster),
        )?;
    }
    Ok(())
}
