//! Scheduler integration: concurrency, manual order, pause/resume, restart.

use std::path::Path;
use std::time::Duration;

use axum::Router;
use axum::response::IntoResponse;
use axum::routing::get;

use dlm::config::{Config, RuntimePaths};
use dlm::core::types::{Download, Move, Status};
use dlm::daemon;
use dlm::ipc::{self, Request, Response};

const DATA: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const BODY_DELAY: Duration = Duration::from_millis(250);

async fn slow() -> impl IntoResponse {
    tokio::time::sleep(BODY_DELAY).await;
    DATA.to_vec()
}

async fn named() -> impl IntoResponse {
    tokio::time::sleep(BODY_DELAY).await;
    (
        [(
            axum::http::header::CONTENT_DISPOSITION,
            "attachment; filename=\"real-name.bin\"",
        )],
        DATA.to_vec(),
    )
}

async fn serve() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/slow", get(slow))
                .route("/named", get(named)),
        )
        .await
        .expect("serve");
    });
    format!("http://{addr}")
}

fn config(dir: &Path, max_concurrent: usize) -> Config {
    Config {
        download_dir: dir.to_path_buf(),
        max_concurrent,
        connections_per_download: 1,
        listen_port: 0,
        seed: false,
        tray: false,
        editor: None,
        theme: dlm::config::Theme::default(),
        keys: dlm::config::Keys::default(),
    }
}

async fn start_daemon(
    config: Config,
    paths: RuntimePaths,
) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    let handle = tokio::spawn(daemon::run(config, paths.clone()));
    for _ in 0..200 {
        if ipc::is_running(&paths.socket).await {
            return handle;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("daemon did not start");
}

async fn call(socket: &Path, request: &Request) -> Response {
    ipc::call(socket, request).await.expect("ipc call")
}

async fn add(socket: &Path, base: &str, name: &str) -> i64 {
    match call(
        socket,
        &Request::Add {
            source: format!("{base}/slow"),
            dir: None,
            name: Some(name.to_owned()),
            hook: None,
        },
    )
    .await
    {
        Response::Added { download } => download.id,
        other => panic!("unexpected response: {other:?}"),
    }
}

async fn add_source(socket: &Path, source: &str) -> i64 {
    match call(
        socket,
        &Request::Add {
            source: source.to_owned(),
            dir: None,
            name: None,
            hook: None,
        },
    )
    .await
    {
        Response::Added { download } => download.id,
        other => panic!("unexpected response: {other:?}"),
    }
}

async fn list(socket: &Path) -> Vec<Download> {
    match call(socket, &Request::List).await {
        Response::List { downloads } => downloads,
        other => panic!("unexpected response: {other:?}"),
    }
}

async fn status_of(socket: &Path, id: i64) -> Status {
    list(socket)
        .await
        .into_iter()
        .find(|download| download.id == id)
        .expect("download exists")
        .status
}

async fn wait_status(socket: &Path, id: i64, expected: Status) {
    for _ in 0..1000 {
        if status_of(socket, id).await == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("download {id} did not reach {expected:?}");
}

async fn stop(socket: &Path, handle: tokio::task::JoinHandle<anyhow::Result<()>>) {
    match call(socket, &Request::Shutdown).await {
        Response::Ok => {}
        other => panic!("unexpected response: {other:?}"),
    }
    handle.await.expect("join").expect("daemon exits cleanly");
}

#[tokio::test]
async fn respects_concurrency_and_manual_order() {
    let base = serve().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(&dir.path().join("state"));
    let handle = start_daemon(config(dir.path(), 1), paths.clone()).await;

    let a = add(&paths.socket, &base, "a.bin").await;
    let b = add(&paths.socket, &base, "b.bin").await;
    let c = add(&paths.socket, &base, "c.bin").await;
    match call(
        &paths.socket,
        &Request::Move {
            id: c,
            direction: Move::Top,
        },
    )
    .await
    {
        Response::Ok => {}
        other => panic!("unexpected response: {other:?}"),
    }

    let mut completion = Vec::new();
    let mut max_active = 0;
    for _ in 0..2000 {
        let downloads = list(&paths.socket).await;
        max_active = max_active.max(
            downloads
                .iter()
                .filter(|download| download.status == Status::Downloading)
                .count(),
        );
        for download in downloads {
            if download.status == Status::Completed && !completion.contains(&download.id) {
                completion.push(download.id);
            }
        }
        if completion.len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // `a` was already running when the reorder happened; the reorder decides
    // which queued download goes next.
    assert_eq!(completion, vec![a, c, b], "queue order must drive dispatch");
    assert_eq!(max_active, 1, "max_concurrent must be respected");
    for name in ["a.bin", "b.bin", "c.bin"] {
        assert_eq!(std::fs::read(dir.path().join(name)).expect("read"), DATA);
    }

    stop(&paths.socket, handle).await;
}

#[tokio::test]
async fn pauses_and_resumes_a_download() {
    let base = serve().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(&dir.path().join("state"));
    let handle = start_daemon(config(dir.path(), 1), paths.clone()).await;

    let id = add(&paths.socket, &base, "p.bin").await;
    wait_status(&paths.socket, id, Status::Downloading).await;

    match call(&paths.socket, &Request::Pause { id: Some(id) }).await {
        Response::Ok => {}
        other => panic!("unexpected response: {other:?}"),
    }
    wait_status(&paths.socket, id, Status::Paused).await;

    tokio::time::sleep(BODY_DELAY * 2).await;
    assert_eq!(
        status_of(&paths.socket, id).await,
        Status::Paused,
        "a paused download must not finish in the background"
    );

    match call(&paths.socket, &Request::Resume { id: Some(id) }).await {
        Response::Ok => {}
        other => panic!("unexpected response: {other:?}"),
    }
    wait_status(&paths.socket, id, Status::Completed).await;
    assert_eq!(std::fs::read(dir.path().join("p.bin")).expect("read"), DATA);

    stop(&paths.socket, handle).await;
}

#[tokio::test]
async fn removes_a_download_from_the_queue() {
    let base = serve().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(&dir.path().join("state"));
    let handle = start_daemon(config(dir.path(), 1), paths.clone()).await;

    let id = add(&paths.socket, &base, "x.bin").await;
    wait_status(&paths.socket, id, Status::Downloading).await;

    match call(
        &paths.socket,
        &Request::Remove {
            id,
            delete_files: true,
        },
    )
    .await
    {
        Response::Ok => {}
        other => panic!("unexpected response: {other:?}"),
    }
    assert!(list(&paths.socket).await.is_empty());

    stop(&paths.socket, handle).await;
}

#[tokio::test]
async fn adopts_the_server_filename_for_auto_named_downloads() {
    let base = serve().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(&dir.path().join("state"));
    let handle = start_daemon(config(dir.path(), 1), paths.clone()).await;

    let id = add_source(&paths.socket, &format!("{base}/named")).await;
    wait_status(&paths.socket, id, Status::Completed).await;

    let download = list(&paths.socket)
        .await
        .into_iter()
        .find(|download| download.id == id)
        .expect("download exists");
    assert_eq!(download.name, "real-name.bin");
    assert_eq!(
        std::fs::read(dir.path().join("real-name.bin")).expect("read"),
        DATA
    );

    stop(&paths.socket, handle).await;
}

#[tokio::test]
async fn runs_the_completion_hook_with_the_final_path() {
    let base = serve().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(&dir.path().join("state"));
    let handle = start_daemon(config(dir.path(), 1), paths.clone()).await;

    let marker = dir.path().join("hook-ran");
    let script = dir.path().join("hook.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"$1\" > \"{}\"\n", marker.display()),
    )
    .expect("script");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&script).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod");
    }

    let id = match call(
        &paths.socket,
        &Request::Add {
            source: format!("{base}/named"),
            dir: None,
            name: None,
            hook: None,
        },
    )
    .await
    {
        Response::Added { download } => download.id,
        other => panic!("unexpected response: {other:?}"),
    };
    // Attach the hook while the download is running: it must still run.
    match call(
        &paths.socket,
        &Request::SetHook {
            id,
            hook: Some(script.to_string_lossy().into_owned()),
        },
    )
    .await
    {
        Response::Ok => {}
        other => panic!("unexpected response: {other:?}"),
    }
    wait_status(&paths.socket, id, Status::Completed).await;

    for _ in 0..200 {
        if marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let recorded = std::fs::read_to_string(&marker).expect("hook ran");
    assert!(recorded.trim().ends_with("real-name.bin"), "{recorded}");

    stop(&paths.socket, handle).await;
}

#[tokio::test]
async fn writes_a_named_download_log_with_hook_output() {
    let base = serve().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(&dir.path().join("state"));
    let handle = start_daemon(config(dir.path(), 1), paths.clone()).await;

    let script = dir.path().join("hook.sh");
    std::fs::write(&script, "#!/bin/sh\necho \"hook says $1\"\n").expect("script");

    let id = match call(
        &paths.socket,
        &Request::Add {
            source: format!("{base}/named"),
            dir: None,
            name: None,
            hook: Some(script.to_string_lossy().into_owned()),
        },
    )
    .await
    {
        Response::Added { download } => download.id,
        other => panic!("unexpected response: {other:?}"),
    };
    wait_status(&paths.socket, id, Status::Completed).await;

    let logs_dir = paths.logs_dir();
    let mut log = None;
    for _ in 0..200 {
        if let Ok(entries) = std::fs::read_dir(&logs_dir) {
            log = entries.flatten().map(|entry| entry.path()).find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("real-name-") && name.ends_with(".log"))
            });
        }
        if log
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .is_some_and(|contents| contents.contains("hook says"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let log = log.expect("log named after the downloaded file");
    let contents = std::fs::read_to_string(&log).expect("read log");
    assert!(contents.contains("started:"), "{contents}");
    assert!(contents.contains("completed:"), "{contents}");
    assert!(contents.contains("hook says"), "{contents}");
    assert!(contents.contains("real-name.bin"), "{contents}");

    stop(&paths.socket, handle).await;
}

#[tokio::test]
async fn resumes_the_queue_after_a_daemon_restart() {
    let base = serve().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(&dir.path().join("state"));
    let config = config(dir.path(), 1);

    let handle = start_daemon(config.clone(), paths.clone()).await;
    let id = add(&paths.socket, &base, "r.bin").await;
    wait_status(&paths.socket, id, Status::Downloading).await;
    stop(&paths.socket, handle).await;

    let handle = start_daemon(config, paths.clone()).await;
    wait_status(&paths.socket, id, Status::Completed).await;
    assert_eq!(std::fs::read(dir.path().join("r.bin")).expect("read"), DATA);

    stop(&paths.socket, handle).await;
}
