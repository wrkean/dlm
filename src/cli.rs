//! Command-line surface: argument types and human-readable rendering.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::core::types::Download;
use crate::ipc::DaemonStatus;

/// Terminal download manager.
#[derive(Debug, Parser)]
#[command(name = "dlm", version)]
pub struct Cli {
    /// Use an alternative configuration file.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Enqueue a download
    Add(AddArgs),
    /// List the queue
    List(ListArgs),
    /// Show daemon health
    Status(StatusArgs),
    /// Pause a download (or all)
    Pause(TargetArgs),
    /// Resume a download (or all paused/failed)
    Resume(TargetArgs),
    /// Reorder a download in the queue
    Move(MoveArgs),
    /// Remove a download from the queue
    Remove(RemoveArgs),
    /// Run the daemon in the foreground
    Daemon,
}

#[derive(Debug, Args)]
pub struct RemoveArgs {
    /// Download id
    pub id: i64,
    /// Also delete the downloaded files
    #[arg(long)]
    pub delete_files: bool,
}

#[derive(Debug, Args)]
pub struct MoveArgs {
    /// Download id
    pub id: i64,
    /// Direction: up, down, top, or bottom
    #[arg(value_name = "DIRECTION")]
    pub direction: crate::core::types::Move,
}

/// A download id, or `all`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    All,
    Id(i64),
}

impl Target {
    /// Protocol representation: `None` means all.
    pub fn id(self) -> Option<i64> {
        match self {
            Self::All => None,
            Self::Id(id) => Some(id),
        }
    }
}

impl std::str::FromStr for Target {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == "all" {
            return Ok(Self::All);
        }
        value
            .parse()
            .map(Self::Id)
            .map_err(|_| format!("expected a download id or \"all\", got {value:?}"))
    }
}

#[derive(Debug, Args)]
pub struct TargetArgs {
    /// Download id, or "all"
    pub target: Target,
}

#[derive(Debug, Args)]
pub struct AddArgs {
    /// URL, magnet link, or .torrent path
    pub source: String,
    /// Destination directory (defaults to the configured download dir)
    #[arg(long, value_name = "PATH")]
    pub dir: Option<PathBuf>,
    /// Display name (defaults to the last path segment)
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// Script to run when the download completes (receives the file path)
    #[arg(long, value_name = "SCRIPT")]
    pub on_complete: Option<PathBuf>,
    /// Write the download to PATH; "-" streams it to stdout as it arrives
    #[arg(
        short = 'o',
        long,
        value_name = "PATH",
        conflicts_with_all = ["dir", "name"]
    )]
    pub output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Machine-readable output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Machine-readable output
    #[arg(long)]
    pub json: bool,
}

/// Human-readable queue table.
pub fn render_list(downloads: &[Download]) -> String {
    if downloads.is_empty() {
        return "No downloads.\n".to_owned();
    }
    let mut out = String::from("ID  STATUS       PROGRESS       NAME\n");
    for download in downloads {
        let progress = match download.total_bytes {
            Some(total) if total > 0 => {
                format!("{:.1}%", 100.0 * download.done_bytes as f64 / total as f64)
            }
            Some(_) => "100.0%".to_owned(),
            None => format!("{} B", download.done_bytes),
        };
        out.push_str(&format!(
            "{:<3} {:<12} {:<14} {}\n",
            download.id,
            download.status.as_str(),
            progress,
            download.name
        ));
    }
    out
}

/// Human-readable daemon health line.
pub fn render_status(status: &DaemonStatus) -> String {
    format!(
        "daemon running: pid {}, v{}, uptime {}s, {}/{} downloads active\n",
        status.pid,
        status.version,
        status.uptime_secs,
        status.active_downloads,
        status.total_downloads
    )
}
