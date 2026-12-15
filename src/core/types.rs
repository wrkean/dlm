//! Domain types shared by the store, engines, daemon, and UI.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How a download is fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadKind {
    Http,
    Torrent,
}

impl DownloadKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Torrent => "torrent",
        }
    }
}

impl std::str::FromStr for DownloadKind {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "http" => Ok(Self::Http),
            "torrent" => Ok(Self::Torrent),
            other => Err(format!("unknown download kind: {other}")),
        }
    }
}

/// Lifecycle state of a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Downloading,
    Paused,
    Completed,
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Error => "error",
        }
    }
}

impl std::str::FromStr for Status {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "queued" => Ok(Self::Queued),
            "downloading" => Ok(Self::Downloading),
            "paused" => Ok(Self::Paused),
            "completed" => Ok(Self::Completed),
            "error" => Ok(Self::Error),
            other => Err(format!("unknown status: {other}")),
        }
    }
}

/// A queued or finished download, as persisted in the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    pub id: i64,
    pub kind: DownloadKind,
    pub source: String,
    pub name: String,
    pub dir: PathBuf,
    pub status: Status,
    /// User-controlled order in the queue; contiguous from zero.
    pub queue_pos: i64,
    pub total_bytes: Option<u64>,
    pub done_bytes: u64,
    pub error: Option<String>,
    /// Script run by the daemon when the download completes.
    pub hook: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Everything needed to enqueue a new download.
#[derive(Debug, Clone)]
pub struct NewDownload {
    pub kind: DownloadKind,
    pub source: String,
    pub name: String,
    pub dir: PathBuf,
    pub hook: Option<String>,
}

/// One byte range of an HTTP download, with its own resume progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub idx: u64,
    pub start: u64,
    /// Inclusive end offset.
    pub end: u64,
    pub done_bytes: u64,
}

impl Segment {
    /// Total size of the range in bytes.
    pub fn byte_len(self) -> u64 {
        self.end - self.start + 1
    }
}

/// Direction for a manual queue reorder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Move {
    Up,
    Down,
    Top,
    Bottom,
}

impl std::str::FromStr for Move {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "up" => Ok(Self::Up),
            "down" => Ok(Self::Down),
            "top" => Ok(Self::Top),
            "bottom" => Ok(Self::Bottom),
            other => Err(format!("expected up, down, top, or bottom, got {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_roundtrips_through_text() {
        for status in [
            Status::Queued,
            Status::Downloading,
            Status::Paused,
            Status::Completed,
            Status::Error,
        ] {
            assert_eq!(status.as_str().parse::<Status>(), Ok(status));
        }
        assert!("bogus".parse::<Status>().is_err());
    }

    #[test]
    fn kind_roundtrips_through_text() {
        for kind in [DownloadKind::Http, DownloadKind::Torrent] {
            assert_eq!(kind.as_str().parse::<DownloadKind>(), Ok(kind));
        }
        assert!("ftp".parse::<DownloadKind>().is_err());
    }

    #[test]
    fn segment_len_is_inclusive() {
        let segment = Segment {
            idx: 0,
            start: 10,
            end: 19,
            done_bytes: 0,
        };
        assert_eq!(segment.byte_len(), 10);
    }
}
