//! Desktop tray icon (StatusNotifierItem) for the daemon.
//!
//! Best effort: when no D-Bus session or StatusNotifier host is available,
//! [`spawn`] returns `None` and the daemon runs unchanged.

use std::process::Command;
use std::sync::Arc;

use ksni::menu::StandardItem;
use ksni::{Handle, MenuItem, ToolTip, Tray as TrayItem, TrayMethods};
use tokio::sync::Notify;

use crate::core::queue::Scheduler;
use crate::core::types::{Download, Status};

/// Icon used for the tray item; part of the freedesktop icon naming spec.
const ICON: &str = "folder-download";

/// Aggregate queue state shown by the tray icon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub downloading: usize,
    pub queued: usize,
    pub paused: usize,
    pub completed: usize,
    pub failed: usize,
    /// Bytes still accounted for: unfinished downloads with a known size.
    pub done_bytes: u64,
    pub total_bytes: u64,
}

impl Summary {
    /// Summarize a queue listing.
    pub fn from_downloads(downloads: &[Download]) -> Self {
        let mut summary = Self::default();
        for download in downloads {
            match download.status {
                Status::Downloading => summary.downloading += 1,
                Status::Queued => summary.queued += 1,
                Status::Paused => summary.paused += 1,
                Status::Completed => summary.completed += 1,
                Status::Error => summary.failed += 1,
            }
            if matches!(download.status, Status::Completed | Status::Error) {
                continue;
            }
            if let Some(total) = download.total_bytes {
                summary.total_bytes = summary.total_bytes.saturating_add(total);
                summary.done_bytes = summary
                    .done_bytes
                    .saturating_add(download.done_bytes.min(total));
            }
        }
        summary
    }

    /// Downloads that are running or waiting to run.
    fn remaining(&self) -> usize {
        self.downloading + self.queued
    }

    /// Overall progress of the unfinished downloads, when sizes are known.
    fn percent(&self) -> Option<u8> {
        (self.total_bytes > 0).then(|| {
            let percent = self.done_bytes.saturating_mul(100) / self.total_bytes;
            u8::try_from(percent.min(100)).unwrap_or(100)
        })
    }

    /// One-line state, used for the menu header and the tooltip.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if self.downloading > 0 {
            parts.push(format!("{} downloading", self.downloading));
        }
        if self.queued > 0 {
            parts.push(format!("{} queued", self.queued));
        }
        if self.paused > 0 {
            parts.push(format!("{} paused", self.paused));
        }
        if self.failed > 0 {
            parts.push(format!("{} failed", self.failed));
        }
        if parts.is_empty() {
            return if self.completed > 0 {
                format!("{} completed", self.completed)
            } else {
                "idle".to_owned()
            };
        }
        if let Some(percent) = self.percent() {
            parts.push(format!("{percent}%"));
        }
        parts.join(" · ")
    }
}

/// The StatusNotifierItem implementation shown in the taskbar.
struct DlmTray {
    summary: Summary,
    scheduler: Scheduler,
    shutdown: Arc<Notify>,
    /// Command that opens the TUI in a terminal, when one was found.
    open: Option<Vec<String>>,
}

impl TrayItem for DlmTray {
    fn id(&self) -> String {
        "dlm".to_owned()
    }

    fn title(&self) -> String {
        "dlm".to_owned()
    }

    fn icon_name(&self) -> String {
        ICON.to_owned()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: ICON.to_owned(),
            title: "dlm".to_owned(),
            description: self.summary.label(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let summary = &self.summary;
        vec![
            StandardItem {
                label: summary.label(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Pause all".to_owned(),
                enabled: summary.remaining() > 0,
                activate: Box::new(|tray: &mut Self| {
                    tray.scheduler.pause(None);
                    tray.scheduler.notify();
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Resume all".to_owned(),
                enabled: summary.paused > 0 || summary.failed > 0,
                activate: Box::new(|tray: &mut Self| {
                    tray.scheduler.resume(None);
                    tray.scheduler.notify();
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Open dlm".to_owned(),
                visible: self.open.is_some(),
                activate: Box::new(|tray: &mut Self| {
                    if let Some(command) = &tray.open {
                        spawn_open(command);
                    }
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit".to_owned(),
                activate: Box::new(|tray: &mut Self| tray.shutdown.notify_one()),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Handle to the running tray service.
#[derive(Clone)]
pub struct TrayHandle {
    handle: Handle<DlmTray>,
}

impl TrayHandle {
    /// Replace the displayed queue summary.
    pub async fn refresh(&self, downloads: &[Download]) {
        let summary = Summary::from_downloads(downloads);
        let _ = self.handle.update(move |tray| tray.summary = summary).await;
    }

    /// Remove the icon and stop the D-Bus service.
    pub async fn shutdown(&self) {
        self.handle.shutdown().await;
    }
}

/// Spawn the tray icon, or `None` when no StatusNotifier host is available.
pub async fn spawn(scheduler: Scheduler, shutdown: Arc<Notify>) -> Option<TrayHandle> {
    let tray = DlmTray {
        summary: Summary::default(),
        scheduler,
        shutdown,
        open: open_command(),
    };
    let handle = tray.spawn().await.ok()?;
    Some(TrayHandle { handle })
}

/// Command that opens the TUI in a terminal emulator, if one is known.
fn open_command() -> Option<Vec<String>> {
    let exe = std::env::current_exe().ok()?.to_string_lossy().into_owned();
    let terminal = std::env::var("TERMINAL")
        .ok()
        .filter(|terminal| !terminal.trim().is_empty());
    let program = match terminal {
        Some(terminal) => terminal,
        None => ["xdg-terminal-exec", "x-terminal-emulator", "xterm"]
            .into_iter()
            .find(|candidate| on_path(candidate))?
            .to_owned(),
    };
    let mut command = vec![program];
    if !takes_command_directly(&command[0]) {
        command.push("-e".to_owned());
    }
    command.push(exe);
    Some(command)
}

/// Whether a terminal emulator accepts the command without `-e`.
fn takes_command_directly(program: &str) -> bool {
    std::path::Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("xdg-terminal-exec")
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

fn spawn_open(command: &[String]) {
    let Some((program, args)) = command.split_first() else {
        return;
    };
    let _ = Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::core::types::DownloadKind;

    fn download(status: Status, total: Option<u64>, done: u64) -> Download {
        Download {
            id: 1,
            kind: DownloadKind::Http,
            source: "http://example.test/file".to_owned(),
            name: "file".to_owned(),
            dir: PathBuf::from("/tmp"),
            status,
            queue_pos: 0,
            total_bytes: total,
            done_bytes: done,
            error: None,
            hook: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn summary_counts_statuses_and_unfinished_bytes() {
        let summary = Summary::from_downloads(&[
            download(Status::Downloading, Some(1000), 250),
            download(Status::Queued, Some(500), 0),
            download(Status::Paused, Some(500), 100),
            download(Status::Completed, Some(9000), 9000),
            download(Status::Error, Some(4000), 10),
        ]);
        assert_eq!(summary.downloading, 1);
        assert_eq!(summary.queued, 1);
        assert_eq!(summary.paused, 1);
        assert_eq!(summary.completed, 1);
        assert_eq!(summary.failed, 1);
        // Finished downloads (completed or failed) do not skew progress.
        assert_eq!(summary.total_bytes, 2000);
        assert_eq!(summary.done_bytes, 350);
    }

    #[test]
    fn label_reports_progress_and_counts() {
        let summary = Summary::from_downloads(&[
            download(Status::Downloading, Some(1000), 250),
            download(Status::Queued, Some(1000), 0),
        ]);
        assert_eq!(summary.label(), "1 downloading · 1 queued · 12%");
    }

    #[test]
    fn label_without_known_sizes_omits_percent() {
        let summary = Summary::from_downloads(&[download(Status::Downloading, None, 1234)]);
        assert_eq!(summary.label(), "1 downloading");
        assert_eq!(summary.percent(), None);
    }

    #[test]
    fn label_of_an_empty_queue_is_idle() {
        assert_eq!(Summary::default().label(), "idle");
    }

    #[test]
    fn label_of_a_finished_queue_reports_completed() {
        let summary = Summary::from_downloads(&[download(Status::Completed, Some(10), 10)]);
        assert_eq!(summary.label(), "1 completed");
    }

    #[test]
    fn percent_saturates_at_one_hundred() {
        let summary = Summary::from_downloads(&[download(Status::Downloading, Some(10), 99)]);
        assert_eq!(summary.percent(), Some(100));
    }

    #[test]
    fn xdg_terminal_exec_takes_the_command_directly() {
        assert!(takes_command_directly("xdg-terminal-exec"));
        assert!(takes_command_directly("/usr/bin/xdg-terminal-exec"));
        assert!(!takes_command_directly("xterm"));
        assert!(!takes_command_directly("x-terminal-emulator"));
        assert!(!takes_command_directly("kitty"));
    }
}
