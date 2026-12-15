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
    /// Run the daemon in the foreground
    Daemon,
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
