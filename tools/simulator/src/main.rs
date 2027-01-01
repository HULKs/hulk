use std::{num::NonZeroU32, path::PathBuf, time::Duration};

use clap::{CommandFactory, FromArgMatches, Parser};
use color_eyre::{Result, eyre::ContextCompat};
use simulator::setup::Settings;

/// Run a local soccer match with simulated K1 robots.
#[derive(Parser)]
struct Arguments {
    /// HULK checkout. Defaults to the nearest hulk.toml or HULK_DEFAULT_ROOT.
    #[arg(long, overrides_with = "repository_root")]
    repository_root: Option<PathBuf>,
    /// Run a timed match without a window or saved setup.
    #[arg(long)]
    headless: bool,
    /// Duration in simulation seconds for headless runs.
    #[arg(long, requires = "headless", default_value = "10")]
    seconds: NonZeroU32,
    /// Skip setup and start with the defaults below plus any explicit options.
    #[arg(long, conflicts_with = "headless")]
    start: bool,
    /// Loopback TCP port for ROS-Z. Zero selects a free port.
    #[arg(long, default_value_t = 0)]
    port: u16,
    #[command(flatten)]
    settings: Settings,
}

fn main() -> Result<()> {
    color_eyre::install()?;
    let matches = Arguments::command().get_matches();
    let mut args = Arguments::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let paths = simulator::Paths::discover(args.repository_root)?;
    if !args.headless && !args.start {
        args.settings.restore_setup(&matches);
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let router = runtime.block_on(simulator::transport::router(args.port))?;
    let endpoint = runtime
        .block_on(async { router.info().locators().await })
        .first()
        .wrap_err("The simulator router has no listening endpoint")?
        .to_string();
    let prefix = if std::env::current_dir()? == paths.root {
        String::new()
    } else {
        let root = paths.root.display().to_string().replace('\'', "'\\''");
        format!("cd '{root}' && ")
    };
    let target = if args.headless { " /hulks/1" } else { "" };
    println!("Twix: {prefix}./twix{target} --connect {endpoint}");
    if args.headless {
        let directory = simulator::run_headless(
            &runtime,
            args.settings.configuration(&paths, Some(endpoint))?,
            Duration::from_secs(args.seconds.get().into()),
        )?;
        println!("Session saved in {}", directory.display());
    } else {
        simulator::run(
            runtime.handle().clone(),
            endpoint,
            args.settings,
            paths,
            args.start,
        )?;
    }
    Ok(())
}
