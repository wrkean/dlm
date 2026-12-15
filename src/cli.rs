//! Command-line surface.

use std::path::PathBuf;

use clap::Parser;

/// Terminal download manager.
#[derive(Debug, Parser)]
#[command(name = "dlm", version)]
pub struct Cli {
    /// Use an alternative configuration file.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
}
