//! Dispatch of queued downloads with concurrency limits and pause/resume.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::{Notify, watch};

use crate::config::Config;
use crate::core::http::{self, HttpError, ProgressFn};
use crate::core::logs;
use crate::core::store::{Store, StoreError};
use crate::core::types::{Download, Status};

/// Shared scheduler state. Cloning is cheap; all clones see the same queue.
#[derive(Clone)]
pub struct Scheduler {
    store: Arc<Mutex<Store>>,
    config: Arc<Config>,
    client: reqwest::Client,
    /// Directory where per-download logs are written.
    logs_dir: PathBuf,
    /// Running downloads and their cancellation channels.
    active: Arc<Mutex<HashMap<i64, watch::Sender<()>>>>,
    wake: Arc<Notify>,
}

impl Scheduler {
    pub fn new(store: Arc<Mutex<Store>>, config: Arc<Config>, logs_dir: PathBuf) -> Self {
        Self {
            store,
            config,
            client: reqwest::Client::new(),
            logs_dir,
            active: Arc::new(Mutex::new(HashMap::new())),
            wake: Arc::new(Notify::new()),
        }
    }

    /// Wake signal for the daemon loop when queue state may have changed.
    pub fn wake(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// Ask the daemon loop to pump.
    pub fn notify(&self) {
        self.wake.notify_one();
    }

    /// Number of transfers currently running.
    pub fn active_count(&self) -> usize {
        self.active.lock().map(|active| active.len()).unwrap_or(0)
    }

    /// Downloads left in `downloading` by a previous process become queued.
    pub fn requeue_interrupted(&self) {
        let Ok(store) = self.store.lock() else {
            return;
        };
        let Ok(downloads) = store.list() else {
            return;
        };
        for download in downloads {
            if download.status == Status::Downloading {
                let _ = store.set_status(download.id, Status::Queued, None);
            }
        }
    }

    /// Start queued downloads while slots are free.
    ///
    /// Call from a single owner (the daemon loop) to keep dispatch ordered.
    pub fn pump(&self) {
        loop {
            if self.active_count() >= self.config.max_concurrent {
                return;
            }
            let Some(download) = self.next_queued() else {
                return;
            };
            self.start(download);
        }
    }

    fn next_queued(&self) -> Option<Download> {
        let store = self.store.lock().ok()?;
        let downloads = store.list().ok()?;
        downloads
            .into_iter()
            .find(|download| download.status == Status::Queued)
    }

    fn start(&self, download: Download) {
        let id = download.id;
        if let Ok(store) = self.store.lock() {
            let _ = store.set_status(id, Status::Downloading, None);
        }

        let (cancel_tx, cancel_rx) = watch::channel(());
        if let Ok(mut active) = self.active.lock() {
            active.insert(id, cancel_tx);
        }

        let job = DownloadJob {
            store: Arc::clone(&self.store),
            config: Arc::clone(&self.config),
            client: self.client.clone(),
            logs_dir: self.logs_dir.clone(),
            active: Arc::clone(&self.active),
            wake: Arc::clone(&self.wake),
        };
        tokio::spawn(job.run(download, cancel_rx));
    }

    /// Pause one download, or every queued/downloading one.
    pub fn pause(&self, id: Option<i64>) {
        for id in self.ids_with_status(id, &[Status::Queued, Status::Downloading]) {
            let sender = self
                .active
                .lock()
                .ok()
                .and_then(|active| active.get(&id).cloned());
            if let Some(sender) = sender {
                let _ = sender.send(());
            }
            if let Ok(store) = self.store.lock()
                && let Ok(download) = store.get(id)
                && matches!(download.status, Status::Queued | Status::Downloading)
            {
                let _ = store.set_status(id, Status::Paused, None);
            }
        }
    }

    /// Resume one download, or every paused/failed one.
    pub fn resume(&self, id: Option<i64>) {
        for id in self.ids_with_status(id, &[Status::Paused, Status::Error]) {
            if let Ok(store) = self.store.lock() {
                let _ = store.set_status(id, Status::Queued, None);
            }
        }
    }

    /// Cancel all running transfers and wait (briefly) for them to stop.
    pub async fn cancel_all(&self) {
        let senders: Vec<watch::Sender<()>> = self
            .active
            .lock()
            .map(|active| active.values().cloned().collect())
            .unwrap_or_default();
        for sender in senders {
            let _ = sender.send(());
        }
        for _ in 0..100 {
            if self.active_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    fn ids_with_status(&self, id: Option<i64>, statuses: &[Status]) -> Vec<i64> {
        if let Some(id) = id {
            return vec![id];
        }
        let Ok(store) = self.store.lock() else {
            return Vec::new();
        };
        let Ok(downloads) = store.list() else {
            return Vec::new();
        };
        downloads
            .into_iter()
            .filter(|download| statuses.contains(&download.status))
            .map(|download| download.id)
            .collect()
    }
}

/// One running transfer, detached from the scheduler.
struct DownloadJob {
    store: Arc<Mutex<Store>>,
    config: Arc<Config>,
    client: reqwest::Client,
    logs_dir: PathBuf,
    active: Arc<Mutex<HashMap<i64, watch::Sender<()>>>>,
    wake: Arc<Notify>,
}

/// Errors that end a transfer.
#[derive(Debug, thiserror::Error)]
enum TransferError {
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("internal state lock poisoned")]
    LockPoisoned,
}

impl DownloadJob {
    async fn run(self, download: Download, mut cancel: watch::Receiver<()>) {
        let id = download.id;
        let log_path = logs::log_path(&self.logs_dir, &download.name, &download.created_at);
        log_event(
            &log_path,
            &format!(
                "started: {} -> {}",
                download.source,
                download.dir.join(&download.name).display()
            ),
        );

        let result = tokio::select! {
            result = self.transfer(&download) => Some(result),
            _ = cancel.changed() => None,
        };

        if result.is_none() {
            log_event(
                &log_path,
                "stopped before completion (paused or daemon shutdown)",
            );
        }

        if let Some(result) = result
            && let Ok(store) = self.store.lock()
        {
            match result {
                Ok(final_path) => {
                    // Re-read so a hook attached while downloading still runs.
                    let current = store.get(id).unwrap_or_else(|_| download.clone());
                    let total = current.total_bytes;
                    let _ = store.set_status(id, Status::Completed, None);
                    if let Some(total) = total {
                        let _ = store.set_progress(id, total, Some(total));
                    }
                    let final_log =
                        logs::log_path(&self.logs_dir, &current.name, &current.created_at);
                    move_log(&log_path, &final_log);
                    log_event(
                        &final_log,
                        &format!(
                            "completed: {} ({} bytes)",
                            final_path.display(),
                            total.unwrap_or(current.done_bytes)
                        ),
                    );
                    drop(store);
                    run_hook(&current, &final_path, &final_log);
                }
                Err(error) => {
                    log_event(&log_path, &format!("error: {error}"));
                    let _ = store.set_status(id, Status::Error, Some(&error.to_string()));
                }
            }
        }

        if let Ok(mut active) = self.active.lock() {
            active.remove(&id);
        }
        self.wake.notify_one();
    }

    async fn transfer(&self, download: &Download) -> Result<PathBuf, TransferError> {
        let stored = self.lock_store()?.list_segments(download.id)?;
        let probe = http::probe(&self.client, &download.source).await?;

        // Adopt the server's filename when ours was auto-derived from an
        // opaque URL. Explicit names are kept, and an existing .part file is
        // moved along so resume progress survives the rename.
        let mut name = download.name.clone();
        let existing_part = download.dir.join(format!("{name}.part"));
        if name == http::derive_name(&download.source)
            && let Some(remote) = probe.filename.as_deref().and_then(http::sanitize_filename)
            && remote != name
        {
            let target_part = download.dir.join(format!("{remote}.part"));
            let can_rename = if existing_part.exists() {
                move_part_files(&existing_part, &target_part).await
            } else {
                true
            };
            if can_rename && self.lock_store()?.set_name(download.id, &remote).is_ok() {
                name = remote;
            }
        }

        let final_path = download.dir.join(&name);
        let part_path = download.dir.join(format!("{name}.part"));

        let resume = http::resume_from_probe(
            probe,
            &part_path,
            &stored,
            self.config.connections_per_download,
        )
        .await?;

        let total = resume.probe.total_bytes.unwrap_or(0);
        let done: u64 = resume
            .segments
            .iter()
            .map(|segment| segment.done_bytes)
            .sum();
        {
            let store = self.lock_store()?;
            store.replace_segments(download.id, &resume.segments)?;
            store.set_progress(download.id, done, Some(total))?;
        }

        let store = Arc::clone(&self.store);
        let id = download.id;
        let persisted = Arc::new(AtomicU64::new(done));
        let on_progress: ProgressFn = Arc::new(move |update| {
            let last = persisted.load(Ordering::Relaxed);
            if !should_flush(last, update.total_done) {
                return;
            }
            if let Ok(store) = store.lock() {
                let _ = store.record_progress(
                    id,
                    update.segment,
                    update.segment_done,
                    update.total_done,
                );
                persisted.store(update.total_done, Ordering::Relaxed);
            }
        });

        http::download(
            &self.client,
            &resume.probe,
            &resume.segments,
            &part_path,
            &final_path,
            on_progress,
        )
        .await?;
        Ok(final_path)
    }

    fn lock_store(&self) -> Result<MutexGuard<'_, Store>, TransferError> {
        self.store.lock().map_err(|_| TransferError::LockPoisoned)
    }
}

/// Run a download's completion hook, detached, with the final file path.
///
/// Executable scripts run directly; anything else goes through `sh`. The
/// child is reaped by a background task so it never becomes a zombie. Its
/// output is appended to the download's log.
fn run_hook(download: &Download, file: &Path, log_path: &Path) {
    let Some(hook) = download.hook.as_deref() else {
        return;
    };
    let hook = Path::new(hook);
    let mut command = if is_executable(hook) {
        tokio::process::Command::new(hook)
    } else {
        let mut command = tokio::process::Command::new("sh");
        command.arg(hook);
        command
    };
    command
        .arg(file)
        .env("DLM_DOWNLOAD_ID", download.id.to_string())
        .env("DLM_FILE", file)
        .env("DLM_NAME", file.file_name().unwrap_or_default())
        .env("DLM_DIR", &download.dir)
        .stdin(std::process::Stdio::null());

    // Hook output goes to the same log as the download's own events.
    log_event(log_path, &format!("running hook {}", hook.display()));
    let (stdout, stderr) = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        Ok(file) => match file.try_clone() {
            Ok(clone) => (
                std::process::Stdio::from(file),
                std::process::Stdio::from(clone),
            ),
            Err(_) => (std::process::Stdio::null(), std::process::Stdio::null()),
        },
        Err(_) => (std::process::Stdio::null(), std::process::Stdio::null()),
    };
    command.stdout(stdout).stderr(stderr);

    match command.spawn() {
        Ok(mut child) => {
            let log_path = log_path.to_path_buf();
            tokio::spawn(async move {
                let message = match child.wait().await {
                    Ok(status) => format!("hook exited with {status}"),
                    Err(error) => format!("hook wait failed: {error}"),
                };
                log_event(&log_path, &message);
            });
        }
        Err(error) => {
            log_event(log_path, &format!("hook failed to start: {error}"));
            eprintln!("hook for #{} failed to start: {error}", download.id);
        }
    }
}

/// Append a timestamped event to a log, ignoring write failures.
fn log_event(path: &Path, message: &str) {
    let line = format!("[dlm] {} {message}\n", logs::now());
    let _ = logs::append(path, &line);
}

/// Move a log when the download's final name differs from its initial one.
fn move_log(from: &Path, to: &Path) {
    if from == to || !from.exists() {
        return;
    }
    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::rename(from, to);
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Move a `.part` file (and its metadata sidecar) to a new name.
async fn move_part_files(from: &std::path::Path, to: &std::path::Path) -> bool {
    if tokio::fs::rename(from, to).await.is_err() {
        return false;
    }
    let from_meta = http::meta_path(from);
    if from_meta.exists() {
        let _ = tokio::fs::rename(&from_meta, http::meta_path(to)).await;
    }
    true
}

/// Persist progress at most every this many bytes, not on every network chunk.
const PROGRESS_FLUSH_BYTES: u64 = 256 * 1024;

fn should_flush(last_persisted: u64, current: u64) -> bool {
    current.saturating_sub(last_persisted) >= PROGRESS_FLUSH_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_flushed_at_byte_thresholds() {
        assert!(!should_flush(0, PROGRESS_FLUSH_BYTES - 1));
        assert!(should_flush(0, PROGRESS_FLUSH_BYTES));
        assert!(should_flush(PROGRESS_FLUSH_BYTES, PROGRESS_FLUSH_BYTES * 2));
        assert!(!should_flush(
            PROGRESS_FLUSH_BYTES * 2,
            PROGRESS_FLUSH_BYTES * 2 + 10
        ));
    }

    #[tokio::test]
    async fn moves_part_and_meta_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let from = dir.path().join("old.part");
        let to = dir.path().join("new.part");
        std::fs::write(&from, b"data").expect("part");
        std::fs::write(http::meta_path(&from), b"meta").expect("meta");

        assert!(move_part_files(&from, &to).await);

        assert!(!from.exists());
        assert_eq!(std::fs::read(&to).expect("part"), b"data");
        assert_eq!(std::fs::read(http::meta_path(&to)).expect("meta"), b"meta");
    }

    #[tokio::test]
    async fn moving_a_missing_part_file_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        let from = dir.path().join("missing.part");
        let to = dir.path().join("new.part");
        assert!(!move_part_files(&from, &to).await);
    }
}
