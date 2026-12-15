//! Client/server IPC over a Unix socket, using JSON-lines messages.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::core::types::{Download, Move};

/// Requests a client can send to the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Request {
    Add {
        source: String,
        dir: Option<PathBuf>,
        name: Option<String>,
        /// Script to run when the download completes.
        #[serde(default)]
        hook: Option<String>,
    },
    List,
    Status,
    /// Pause one download, or all when `id` is absent.
    Pause {
        id: Option<i64>,
    },
    /// Resume one download, or all paused/failed ones.
    Resume {
        id: Option<i64>,
    },
    /// Reorder a download in the queue.
    Move {
        id: i64,
        direction: Move,
    },
    /// Attach or detach a completion script.
    SetHook {
        id: i64,
        hook: Option<String>,
    },
    /// Delete a download from the queue, optionally with its files.
    Remove {
        id: i64,
        delete_files: bool,
    },
    /// Stop the daemon (used by tests and tooling).
    Shutdown,
}

/// Daemon health, returned by `status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub pid: u32,
    pub version: String,
    pub uptime_secs: u64,
    pub total_downloads: usize,
    pub active_downloads: usize,
}

/// Responses from the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Added { download: Download },
    List { downloads: Vec<Download> },
    Status { status: DaemonStatus },
    Ok,
    Error { message: String },
}

/// Errors from the client side of the protocol.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("failed to talk to the daemon: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid response from the daemon: {0}")]
    Json(#[from] serde_json::Error),
    #[error("daemon closed the connection without a response")]
    Closed,
}

/// Send one request and read the daemon's response.
pub async fn call(socket: &Path, request: &Request) -> Result<Response, ClientError> {
    let stream = UnixStream::connect(socket).await?;
    let (reader, mut writer) = stream.into_split();

    let mut payload = serde_json::to_string(request)?;
    payload.push('\n');
    writer.write_all(payload.as_bytes()).await?;
    writer.flush().await?;

    let mut lines = BufReader::new(reader).lines();
    let line = lines.next_line().await?.ok_or(ClientError::Closed)?;
    Ok(serde_json::from_str(&line)?)
}

/// Whether a daemon is accepting connections at `socket`.
pub async fn is_running(socket: &Path) -> bool {
    UnixStream::connect(socket).await.is_ok()
}
