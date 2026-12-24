use std::{num::NonZeroU32, time::Duration};

use clap::Parser;
use color_eyre::{Result, eyre::ContextCompat};
use simulator::setup::Settings;

/// Run a local soccer match with simulated K1 robots.
#[derive(Parser)]
struct Arguments {
    /// Duration in simulation seconds.
    #[arg(long, default_value = "10")]
    seconds: NonZeroU32,
    /// Loopback TCP port for ROS-Z. Zero selects a free port.
    #[arg(long, default_value_t = 0)]
    port: u16,
    #[command(flatten)]
    settings: Settings,
}

fn main() -> Result<()> {
    color_eyre::install()?;
    let args = Arguments::parse();
    let runtime = tokio::runtime::Runtime::new()?;
    let router = runtime.block_on(simulator::transport::router(args.port))?;
    let endpoint = runtime
        .block_on(async { router.info().locators().await })
        .first()
        .wrap_err("The simulator router has no listening endpoint")?
        .to_string();
    println!("Twix: ./twix /hulks/1 --connect {endpoint}");
    let directory = simulator::run_headless(
        &runtime,
        args.settings.configuration(Some(endpoint))?,
        Duration::from_secs(args.seconds.get().into()),
    )?;
    println!("Session saved in {}", directory.display());
    Ok(())
}
