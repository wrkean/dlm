//! Background daemon that owns the queue, the store, and the engines.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;

use crate::config::{Config, RuntimePaths};
use crate::core::queue::Scheduler;
use crate::core::store::Store;
use crate::core::types::{DownloadKind, NewDownload, Status};
use crate::ipc::{self, DaemonStatus, Request, Response};

/// Run the daemon in the foreground until shutdown.
///
/// Returns immediately (successfully) when another daemon already holds the
/// lock, so racing auto-spawns are harmless.
pub async fn run(config: Config, paths: RuntimePaths) -> anyhow::Result<()> {
    if let Some(parent) = paths.socket.parent() {
        std::fs::create_dir_all(parent).context("create data directory")?;
    }
    let Some(lock) = acquire_lock(&paths.lock)? else {
        eprintln!("dlm daemon is already running");
        return Ok(());
    };

    if paths.socket.exists() {
        match UnixStream::connect(&paths.socket).await {
            Ok(_) => anyhow::bail!("socket {} is already in use", paths.socket.display()),
            Err(_) => {
                std::fs::remove_file(&paths.socket)
                    .with_context(|| format!("remove stale socket {}", paths.socket.display()))?;
            }
        }
    }

    let listener = UnixListener::bind(&paths.socket)
        .with_context(|| format!("bind {}", paths.socket.display()))?;
    let store = Arc::new(Mutex::new(
        Store::open(&paths.database).context("open database")?,
    ));
    let config = Arc::new(config);
    let shutdown = Arc::new(Notify::new());
    let started = Instant::now();
    let scheduler = Scheduler::new(Arc::clone(&store), Arc::clone(&config), paths.logs_dir());
    scheduler.requeue_interrupted();
    scheduler.pump();
    let wake = scheduler.wake();

    #[cfg(target_os = "linux")]
    let tray = if config.tray {
        crate::tray::spawn(scheduler.clone(), Arc::clone(&shutdown)).await
    } else {
        None
    };
    // Keeps the tray summary in step with transfers running in the background.
    #[cfg(target_os = "linux")]
    let tray_refresh = tray.as_ref().map(|tray| {
        let tray = tray.clone();
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let downloads = store
                    .lock()
                    .map(|store| store.list().unwrap_or_default())
                    .unwrap_or_default();
                tray.refresh(&downloads).await;
            }
        })
    });

    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted.context("accept connection")?;
                tokio::spawn(handle_connection(
                    stream,
                    Arc::clone(&store),
                    Arc::clone(&config),
                    scheduler.clone(),
                    Arc::clone(&shutdown),
                    started,
                ));
            }
            () = wake.notified() => scheduler.pump(),
            () = shutdown.notified() => break,
            result = tokio::signal::ctrl_c() => {
                result.context("listen for Ctrl-C")?;
                break;
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(refresh) = tray_refresh {
            refresh.abort();
        }
        if let Some(tray) = tray {
            tray.shutdown().await;
        }
    }
    scheduler.cancel_all().await;
    drop(listener);
    let _ = std::fs::remove_file(&paths.socket);
    drop(lock);
    Ok(())
}

/// Make sure a daemon is listening at `paths.socket`, spawning one if needed.
pub async fn ensure_running(
    paths: &RuntimePaths,
    config_path: Option<&Path>,
) -> anyhow::Result<()> {
    if ipc::is_running(&paths.socket).await {
        return Ok(());
    }

    let exe = std::env::current_exe().context("resolve current executable")?;
    let mut command = std::process::Command::new(exe);
    command.arg("daemon");
    if let Some(config) = config_path {
        command.arg("--config").arg(config);
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    command.spawn().context("spawn daemon")?;

    for _ in 0..60 {
        if ipc::is_running(&paths.socket).await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("daemon did not start at {}", paths.socket.display())
}

/// Take an exclusive lock, or report that another daemon holds it.
fn acquire_lock(path: &Path) -> anyhow::Result<Option<File>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("open lock file {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

async fn handle_connection(
    stream: UnixStream,
    store: Arc<Mutex<Store>>,
    config: Arc<Config>,
    scheduler: Scheduler,
    shutdown: Arc<Notify>,
    started: Instant,
) {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    while let Ok(Some(line)) = lines.next_line().await {
        let request = match serde_json::from_str::<Request>(&line) {
            Ok(request) => request,
            Err(error) => {
                let response = Response::Error {
                    message: format!("invalid request: {error}"),
                };
                if write_response(&mut writer, &response).await.is_err() {
                    break;
                }
                continue;
            }
        };

        let (response, stop) = dispatch(request, &store, &config, &scheduler, started);
        if write_response(&mut writer, &response).await.is_err() {
            break;
        }
        scheduler.notify();
        if stop {
            shutdown.notify_one();
            break;
        }
    }
}

fn dispatch(
    request: Request,
    store: &Mutex<Store>,
    config: &Config,
    scheduler: &Scheduler,
    started: Instant,
) -> (Response, bool) {
    match request {
        Request::Add {
            source,
            dir,
            name,
            hook,
        } => (add(store, config, source, dir, name, hook), false),
        Request::List => (list(store), false),
        Request::Status => (status(store, started), false),
        Request::Pause { id } => {
            scheduler.pause(id);
            (Response::Ok, false)
        }
        Request::Resume { id } => {
            scheduler.resume(id);
            (Response::Ok, false)
        }
        Request::Move { id, direction } => {
            let Ok(mut store) = store.lock() else {
                return (
                    Response::Error {
                        message: "store lock poisoned".to_owned(),
                    },
                    false,
                );
            };
            match store.move_item(id, direction) {
                Ok(()) => (Response::Ok, false),
                Err(error) => (
                    Response::Error {
                        message: error.to_string(),
                    },
                    false,
                ),
            }
        }
        Request::Remove { id, delete_files } => {
            scheduler.pause(Some(id));
            (remove_download(store, id, delete_files), false)
        }
        Request::SetHook { id, hook } => {
            let Ok(store) = store.lock() else {
                return (
                    Response::Error {
                        message: "store lock poisoned".to_owned(),
                    },
                    false,
                );
            };
            match store.set_hook(id, hook.as_deref()) {
                Ok(()) => (Response::Ok, false),
                Err(error) => (
                    Response::Error {
                        message: error.to_string(),
                    },
                    false,
                ),
            }
        }
        Request::Shutdown => (Response::Ok, true),
    }
}

fn remove_download(store: &Mutex<Store>, id: i64, delete_files: bool) -> Response {
    let Ok(mut store) = store.lock() else {
        return Response::Error {
            message: "store lock poisoned".to_owned(),
        };
    };
    let download = match store.get(id) {
        Ok(download) => download,
        Err(error) => {
            return Response::Error {
                message: error.to_string(),
            };
        }
    };
    if let Err(error) = store.remove(id) {
        return Response::Error {
            message: error.to_string(),
        };
    }
    drop(store);

    if delete_files {
        let final_path = download.dir.join(&download.name);
        let part_path = download.dir.join(format!("{}.part", download.name));
        let _ = std::fs::remove_file(&final_path);
        let _ = std::fs::remove_file(&part_path);
        let _ = std::fs::remove_file(crate::core::http::meta_path(&part_path));
    }
    Response::Ok
}

fn add(
    store: &Mutex<Store>,
    config: &Config,
    source: String,
    dir: Option<PathBuf>,
    name: Option<String>,
    hook: Option<String>,
) -> Response {
    let name = name.unwrap_or_else(|| crate::core::http::derive_name(&source));
    let dir = dir.unwrap_or_else(|| config.download_dir.clone());
    let kind = if source.starts_with("magnet:") || source.ends_with(".torrent") {
        DownloadKind::Torrent
    } else {
        DownloadKind::Http
    };
    let new = NewDownload {
        kind,
        source,
        name,
        dir,
        hook,
    };

    let Ok(store) = store.lock() else {
        return Response::Error {
            message: "store lock poisoned".to_owned(),
        };
    };
    match store.add(&new) {
        Ok(download) => Response::Added { download },
        Err(error) => Response::Error {
            message: error.to_string(),
        },
    }
}

fn list(store: &Mutex<Store>) -> Response {
    let Ok(store) = store.lock() else {
        return Response::Error {
            message: "store lock poisoned".to_owned(),
        };
    };
    match store.list() {
        Ok(downloads) => Response::List { downloads },
        Err(error) => Response::Error {
            message: error.to_string(),
        },
    }
}

fn status(store: &Mutex<Store>, started: Instant) -> Response {
    let Ok(store) = store.lock() else {
        return Response::Error {
            message: "store lock poisoned".to_owned(),
        };
    };
    let downloads = match store.list() {
        Ok(downloads) => downloads,
        Err(error) => {
            return Response::Error {
                message: error.to_string(),
            };
        }
    };
    Response::Status {
        status: DaemonStatus {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            uptime_secs: started.elapsed().as_secs(),
            total_downloads: downloads.len(),
            active_downloads: downloads
                .iter()
                .filter(|download| download.status == Status::Downloading)
                .count(),
        },
    }
}

async fn write_response(writer: &mut OwnedWriteHalf, response: &Response) -> std::io::Result<()> {
    let mut payload = serde_json::to_string(response).map_err(std::io::Error::other)?;
    payload.push('\n');
    writer.write_all(payload.as_bytes()).await?;
    writer.flush().await
}
