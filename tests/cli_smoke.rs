//! Integration tests: daemon lifecycle, IPC, and CLI auto-spawn.

use std::path::Path;
use std::time::Duration;

use axum::Router;
use axum::routing::get;

use dlm::config::{Config, RuntimePaths};
use dlm::core::types::{Download, Status};
use dlm::daemon;
use dlm::ipc::{self, DaemonStatus, Request, Response};

/// Config for in-process daemons: no tray icon during tests.
fn test_config() -> Config {
    Config {
        tray: false,
        ..Config::default()
    }
}

/// Keep subprocess daemons from registering a tray icon on the test machine.
fn write_test_config(xdg_config_home: &Path) {
    let config_dir = xdg_config_home.join("dlm");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    std::fs::write(config_dir.join("config.toml"), "tray = false\n").expect("config");
}

async fn wait_until_running(socket: &Path) {
    for _ in 0..200 {
        if ipc::is_running(socket).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("daemon did not start at {}", socket.display());
}

async fn shutdown(socket: &Path) {
    match ipc::call(socket, &Request::Shutdown).await {
        Ok(Response::Ok) => {}
        other => panic!("unexpected shutdown response: {other:?}"),
    }
}

#[tokio::test]
async fn daemon_serves_requests_and_persists_across_restart() {
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(dir.path());
    let config = test_config();

    let handle = tokio::spawn(daemon::run(config.clone(), paths.clone()));
    wait_until_running(&paths.socket).await;

    let added = ipc::call(
        &paths.socket,
        &Request::Add {
            source: "http://127.0.0.1:1/file.zip".into(),
            dir: None,
            name: None,
            hook: None,
        },
    )
    .await
    .expect("add");
    let download = match added {
        Response::Added { download } => download,
        other => panic!("unexpected response: {other:?}"),
    };
    assert_eq!(download.name, "file.zip");
    assert_eq!(download.status, Status::Queued);
    assert_eq!(download.queue_pos, 0);

    let listed = ipc::call(&paths.socket, &Request::List)
        .await
        .expect("list");
    match listed {
        Response::List { downloads } => assert_eq!(downloads.len(), 1),
        other => panic!("unexpected response: {other:?}"),
    }

    let status = ipc::call(&paths.socket, &Request::Status)
        .await
        .expect("status");
    match status {
        Response::Status { status } => {
            assert_eq!(status.total_downloads, 1);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    shutdown(&paths.socket).await;
    handle.await.expect("join").expect("daemon exits cleanly");

    // Restart: the queue is still there.
    let handle = tokio::spawn(daemon::run(config, paths.clone()));
    wait_until_running(&paths.socket).await;
    let listed = ipc::call(&paths.socket, &Request::List)
        .await
        .expect("list after restart");
    match listed {
        Response::List { downloads } => {
            assert_eq!(downloads.len(), 1);
            assert_eq!(downloads[0].name, "file.zip");
        }
        other => panic!("unexpected response: {other:?}"),
    }

    shutdown(&paths.socket).await;
    handle.await.expect("join").expect("daemon exits cleanly");
}

#[tokio::test]
async fn second_daemon_exits_cleanly_via_lock() {
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(dir.path());
    let config = test_config();

    let handle = tokio::spawn(daemon::run(config.clone(), paths.clone()));
    wait_until_running(&paths.socket).await;

    tokio::time::timeout(Duration::from_secs(5), daemon::run(config, paths.clone()))
        .await
        .expect("second daemon returns promptly")
        .expect("second daemon returns ok");

    shutdown(&paths.socket).await;
    handle.await.expect("join").expect("daemon exits cleanly");
}

#[tokio::test]
async fn stale_socket_is_replaced() {
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = RuntimePaths::in_dir(dir.path());
    std::fs::write(&paths.socket, b"stale").expect("stale socket file");

    let handle = tokio::spawn(daemon::run(test_config(), paths.clone()));
    wait_until_running(&paths.socket).await;

    shutdown(&paths.socket).await;
    handle.await.expect("join").expect("daemon exits cleanly");
}

#[tokio::test]
async fn cli_auto_spawns_the_daemon_and_emits_json() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = env!("CARGO_BIN_EXE_dlm");
    let paths = RuntimePaths::in_dir(&dir.path().join("dlm"));
    write_test_config(dir.path());

    let output = std::process::Command::new(bin)
        .args(["add", "http://127.0.0.1:1/cli.bin"])
        .env("XDG_DATA_HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("HOME", dir.path())
        .output()
        .expect("run add");
    assert!(
        output.status.success(),
        "add failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("cli.bin"));

    let output = std::process::Command::new(bin)
        .args(["list", "--json"])
        .env("XDG_DATA_HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("HOME", dir.path())
        .output()
        .expect("run list");
    assert!(
        output.status.success(),
        "list failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let downloads: Vec<Download> = serde_json::from_slice(&output.stdout).expect("valid json");
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].name, "cli.bin");

    let output = std::process::Command::new(bin)
        .args(["status", "--json"])
        .env("XDG_DATA_HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("HOME", dir.path())
        .output()
        .expect("run status");
    assert!(output.status.success());
    let status: DaemonStatus = serde_json::from_slice(&output.stdout).expect("valid status json");
    assert_eq!(status.total_downloads, 1);

    // Stop the auto-spawned daemon so nothing outlives the test.
    shutdown(&paths.socket).await;
    for _ in 0..200 {
        if !paths.socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

const STREAM_BODY: &[u8] = b"streamed body";

/// A local server that serves [`STREAM_BODY`] at `/file`.
async fn serve_stream() -> String {
    let app = Router::new().route("/file", get(|| async { STREAM_BODY.to_vec() }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn cli_streams_the_download_to_stdout_without_a_daemon() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = env!("CARGO_BIN_EXE_dlm");
    let url = serve_stream().await;

    // Async command: the local server runs on this test's runtime.
    let output = tokio::process::Command::new(bin)
        .args(["add", &format!("{url}/file"), "--output", "-"])
        .env("XDG_DATA_HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("HOME", dir.path())
        .output()
        .await
        .expect("run add");

    assert!(
        output.status.success(),
        "stream failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, STREAM_BODY);

    let paths = RuntimePaths::in_dir(&dir.path().join("dlm"));
    assert!(
        !paths.socket.exists(),
        "streaming to stdout must not start the daemon"
    );
}

#[tokio::test]
async fn cli_output_file_sets_the_download_destination() {
    let dir = tempfile::tempdir().expect("temp dir");
    let bin = env!("CARGO_BIN_EXE_dlm");
    let output_path = dir.path().join("nested/custom.bin");
    write_test_config(dir.path());

    let output = std::process::Command::new(bin)
        .args([
            "add",
            "http://127.0.0.1:1/direct.bin",
            "--output",
            output_path.to_str().expect("utf-8 path"),
        ])
        .env("XDG_DATA_HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("HOME", dir.path())
        .output()
        .expect("run add");
    assert!(
        output.status.success(),
        "add failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = std::process::Command::new(bin)
        .args(["list", "--json"])
        .env("XDG_DATA_HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("HOME", dir.path())
        .output()
        .expect("run list");
    let downloads: Vec<Download> = serde_json::from_slice(&output.stdout).expect("valid json");
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].name, "custom.bin");
    assert_eq!(downloads[0].dir, dir.path().join("nested"));

    let paths = RuntimePaths::in_dir(&dir.path().join("dlm"));
    shutdown(&paths.socket).await;
}
