use clap::Parser;

use dlm::cli::Cli;
use dlm::config::Config;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // Consumed by the daemon and engines in later tasks.
    let _config = Config::load(cli.config.as_deref())?;
    Ok(())
}
