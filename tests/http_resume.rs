//! Integration tests against a local axum server (never the public network).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Redirect};
use axum::routing::get;

use dlm::core::http::{
    self, HttpError, PartMeta, Probe, Progress, ProgressFn, download, meta_path, plan_segments,
};
use dlm::core::types::Segment;

const DATA: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

#[derive(Clone)]
struct AppState {
    flaky: Arc<AtomicBool>,
}

fn app(state: AppState) -> Router {
    Router::new()
        .route("/file", get(file))
        .route("/big", get(big))
        .route("/no-range", get(no_range))
        .route("/flaky", get(flaky))
        .route("/redirect", get(redirect))
        .route("/missing", get(missing))
        .with_state(state)
}

const BIG_LEN: usize = 1024 * 1024;

fn pattern_byte(offset: usize) -> u8 {
    (offset % 250) as u8 + 1
}

/// Deterministic non-zero bytes so unwritten regions of a `.part` file stand out.
fn pattern_bytes(start: usize, end: usize) -> Bytes {
    (start..=end).map(pattern_byte).collect::<Vec<u8>>().into()
}

async fn big(headers: HeaderMap) -> impl IntoResponse {
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    match parse_range(range, BIG_LEN) {
        Some((start, end)) => (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{BIG_LEN}"),
                ),
            ],
            pattern_bytes(start, end),
        ),
        None => (
            StatusCode::OK,
            [
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (header::ETAG, "\"v1\"".to_owned()),
            ],
            pattern_bytes(0, BIG_LEN - 1),
        ),
    }
}

async fn file(headers: HeaderMap) -> impl IntoResponse {
    ranged_response(headers, false)
}

async fn flaky(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> impl IntoResponse {
    ranged_response(
        headers,
        state.flaky.load(Ordering::SeqCst) && method != Method::HEAD,
    )
}

/// Range-aware response; `drop_half` sends only half of the requested range
/// while still claiming the full one, simulating a connection that dies.
fn ranged_response(headers: HeaderMap, drop_half: bool) -> axum::response::Response {
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    match parse_range(range, DATA.len()) {
        Some((start, end)) => {
            let body_end = if drop_half {
                start + (end - start) / 2
            } else {
                end
            };
            (
                StatusCode::PARTIAL_CONTENT,
                [
                    (header::ACCEPT_RANGES, "bytes".to_owned()),
                    (
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{}", DATA.len()),
                    ),
                    (header::ETAG, "\"v1\"".to_owned()),
                ],
                DATA[start..=body_end].to_vec(),
            )
                .into_response()
        }
        None => (
            StatusCode::OK,
            [
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (header::ETAG, "\"v1\"".to_owned()),
            ],
            DATA.to_vec(),
        )
            .into_response(),
    }
}

async fn no_range() -> impl IntoResponse {
    ([(header::ETAG, "\"v1\"")], DATA.to_vec())
}

async fn redirect() -> Redirect {
    Redirect::temporary("/file")
}

async fn missing() -> StatusCode {
    StatusCode::NOT_FOUND
}

fn parse_range(value: Option<&str>, len: usize) -> Option<(usize, usize)> {
    let spec = value?.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    let start: usize = start.parse().ok()?;
    if start >= len {
        return None;
    }
    let end: usize = if end.is_empty() {
        len - 1
    } else {
        end.parse().ok()?
    };
    Some((start, end.min(len - 1)))
}

async fn serve(state: AppState) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app(state)).await.expect("serve");
    });
    format!("http://{addr}")
}

async fn base_url() -> String {
    serve(AppState {
        flaky: Arc::new(AtomicBool::new(false)),
    })
    .await
}

fn meta_for(probe: &Probe) -> PartMeta {
    PartMeta {
        url: probe.url.clone(),
        etag: probe.etag.clone(),
        last_modified: probe.last_modified.clone(),
        total_bytes: probe.total_bytes.expect("total"),
    }
}

fn write_part(part: &Path, len: usize, meta: &PartMeta) {
    std::fs::write(part, vec![0u8; len]).expect("part");
    std::fs::write(meta_path(part), serde_json::to_vec(meta).expect("json")).expect("meta");
}

// --- probing -------------------------------------------------------------

#[tokio::test]
async fn probe_detects_range_support_and_metadata() {
    let base = base_url().await;
    let probe = http::probe(&reqwest::Client::new(), &format!("{base}/file"))
        .await
        .expect("probe");
    assert!(probe.accepts_ranges);
    assert_eq!(probe.total_bytes, Some(DATA.len() as u64));
    assert_eq!(probe.etag.as_deref(), Some("\"v1\""));
    assert!(probe.url.ends_with("/file"));
}

#[tokio::test]
async fn probe_falls_back_when_ranges_are_unsupported() {
    let base = base_url().await;
    let probe = http::probe(&reqwest::Client::new(), &format!("{base}/no-range"))
        .await
        .expect("probe");
    assert!(!probe.accepts_ranges);
    assert_eq!(probe.total_bytes, Some(DATA.len() as u64));
    assert_eq!(probe.plan(8).len(), 1);
}

#[tokio::test]
async fn probe_follows_redirects() {
    let base = base_url().await;
    let probe = http::probe(&reqwest::Client::new(), &format!("{base}/redirect"))
        .await
        .expect("probe");
    assert!(probe.url.ends_with("/file"));
    assert_eq!(probe.total_bytes, Some(DATA.len() as u64));
}

#[tokio::test]
async fn probe_reports_http_errors() {
    let base = base_url().await;
    let error = http::probe(&reqwest::Client::new(), &format!("{base}/missing"))
        .await
        .expect_err("404 must be an error");
    match error {
        HttpError::Status { status, .. } => assert_eq!(status, StatusCode::NOT_FOUND),
        other => panic!("unexpected error: {other:?}"),
    }
}

// --- downloading ---------------------------------------------------------

#[tokio::test]
async fn downloads_a_file_in_parallel_segments() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let probe = http::probe(&client, &format!("{base}/file"))
        .await
        .expect("probe");
    let segments = probe.plan(4);
    assert_eq!(segments.len(), 4);

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("file.part");
    let final_path = dir.path().join("file.bin");

    let totals = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&totals);
    let on_progress: ProgressFn = Arc::new(move |progress: Progress| {
        sink.lock().expect("lock").push(progress.total_done);
    });

    download(&client, &probe, &segments, &part, &final_path, on_progress)
        .await
        .expect("download");

    assert_eq!(std::fs::read(&final_path).expect("read"), DATA);
    assert!(!part.exists(), "part file must be renamed away");

    let mut totals = totals.lock().expect("lock").clone();
    totals.sort_unstable();
    assert_eq!(totals.last().copied(), Some(DATA.len() as u64));
    assert!(
        totals.windows(2).all(|pair| pair[0] < pair[1]),
        "progress must strictly advance: {totals:?}"
    );
}

#[tokio::test]
async fn progress_is_reported_only_after_bytes_reach_disk() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let probe = http::probe(&client, &format!("{base}/big"))
        .await
        .expect("probe");
    assert_eq!(probe.total_bytes, Some(BIG_LEN as u64));
    let segments = probe.plan(2);
    assert_eq!(segments.len(), 2);

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("big.part");
    let final_path = dir.path().join("big.bin");

    let starts: Vec<usize> = segments.iter().map(|s| s.start as usize).collect();
    let part_in_callback = part.clone();
    let on_progress: ProgressFn = Arc::new(move |update: Progress| {
        let start = starts[update.segment as usize];
        let on_disk = std::fs::read(&part_in_callback).expect("read part in callback");
        for offset in 0..update.segment_done as usize {
            assert_eq!(
                on_disk[start + offset],
                pattern_byte(start + offset),
                "byte {offset} of segment {} reported before it reached disk",
                update.segment
            );
        }
    });

    download(&client, &probe, &segments, &part, &final_path, on_progress)
        .await
        .expect("download");

    let written = std::fs::read(&final_path).expect("read");
    assert_eq!(written.len(), BIG_LEN);
    assert!(
        written
            .iter()
            .enumerate()
            .all(|(i, byte)| *byte == pattern_byte(i))
    );
}

#[tokio::test]
async fn downloads_single_stream_without_range_support() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let probe = http::probe(&client, &format!("{base}/no-range"))
        .await
        .expect("probe");
    let segments = probe.plan(8);
    assert_eq!(segments.len(), 1);

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("file.part");
    let final_path = dir.path().join("file.bin");
    let on_progress: ProgressFn = Arc::new(|_| {});

    download(&client, &probe, &segments, &part, &final_path, on_progress)
        .await
        .expect("download");

    assert_eq!(std::fs::read(&final_path).expect("read"), DATA);
}

#[tokio::test]
async fn rejects_a_server_that_ignores_ranges_for_segments() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let probe = Probe {
        url: format!("{base}/no-range"),
        total_bytes: Some(DATA.len() as u64),
        accepts_ranges: true,
        etag: None,
        last_modified: None,
        filename: None,
    };
    let segments = plan_segments(DATA.len() as u64, 4);

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("file.part");
    let final_path = dir.path().join("file.bin");
    let on_progress: ProgressFn = Arc::new(|_| {});

    let error = download(&client, &probe, &segments, &part, &final_path, on_progress)
        .await
        .expect_err("must reject ignored ranges");
    assert!(matches!(error, HttpError::RangeNotHonored { .. }));
}

// --- streaming -----------------------------------------------------------

#[tokio::test]
async fn streams_the_body_into_the_writer() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let mut out = Vec::new();

    let written = http::stream(&client, &format!("{base}/file"), &mut out)
        .await
        .expect("stream");

    assert_eq!(written, DATA.len() as u64);
    assert_eq!(out, DATA);
}

#[tokio::test]
async fn stream_follows_redirects_and_reports_http_errors() {
    let base = base_url().await;
    let client = reqwest::Client::new();

    let mut out = Vec::new();
    http::stream(&client, &format!("{base}/redirect"), &mut out)
        .await
        .expect("redirect");
    assert_eq!(out, DATA);

    let error = http::stream(&client, &format!("{base}/missing"), &mut Vec::new())
        .await
        .expect_err("404 must be an error");
    match error {
        HttpError::Status { status, .. } => assert_eq!(status, StatusCode::NOT_FOUND),
        other => panic!("unexpected error: {other:?}"),
    }
}

// --- resume --------------------------------------------------------------

#[tokio::test]
async fn resume_keeps_progress_when_nothing_changed() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let probe = http::probe(&client, &format!("{base}/file"))
        .await
        .expect("probe");
    let mut segments = probe.plan(4);
    segments[0].done_bytes = 5;
    segments[2].done_bytes = 3;

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("file.part");
    write_part(&part, DATA.len(), &meta_for(&probe));

    let resume = http::prepare_resume(&client, &probe.url, &part, &segments, 4)
        .await
        .expect("resume");
    assert!(!resume.restarted);
    assert_eq!(resume.segments, segments);
}

#[tokio::test]
async fn resume_restarts_when_the_server_file_changed() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let probe = http::probe(&client, &format!("{base}/file"))
        .await
        .expect("probe");
    let segments = probe.plan(4);

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("file.part");
    let mut meta = meta_for(&probe);
    meta.etag = Some("\"old\"".to_owned());
    write_part(&part, DATA.len(), &meta);

    let resume = http::prepare_resume(&client, &probe.url, &part, &segments, 4)
        .await
        .expect("resume");
    assert!(resume.restarted);
    assert_eq!(resume.segments, probe.plan(4));
    assert!(
        resume
            .segments
            .iter()
            .all(|segment| segment.done_bytes == 0)
    );
}

#[tokio::test]
async fn resume_clamps_progress_when_the_part_file_is_truncated() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let probe = http::probe(&client, &format!("{base}/file"))
        .await
        .expect("probe");
    let mut segments = probe.plan(4);
    for segment in &mut segments {
        segment.done_bytes = segment.byte_len();
    }

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("file.part");
    write_part(&part, 15, &meta_for(&probe));

    let resume = http::prepare_resume(&client, &probe.url, &part, &segments, 4)
        .await
        .expect("resume");
    assert!(resume.restarted);
    let done: Vec<u64> = resume
        .segments
        .iter()
        .map(|segment| segment.done_bytes)
        .collect();
    assert_eq!(done, [9, 6, 0, 0]);
    assert_eq!(
        std::fs::metadata(&part).expect("part").len(),
        DATA.len() as u64
    );
}

#[tokio::test]
async fn resume_replans_when_segments_have_gaps() {
    let base = base_url().await;
    let client = reqwest::Client::new();
    let probe = http::probe(&client, &format!("{base}/file"))
        .await
        .expect("probe");
    let mut segments = probe.plan(4);
    segments[2].start += 1;

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("file.part");
    write_part(&part, DATA.len(), &meta_for(&probe));

    let resume = http::prepare_resume(&client, &probe.url, &part, &segments, 4)
        .await
        .expect("resume");
    assert!(resume.restarted);
    assert_eq!(resume.segments, probe.plan(4));
}

#[tokio::test]
async fn resumes_after_a_dropped_connection() {
    let flaky = Arc::new(AtomicBool::new(true));
    let base = serve(AppState {
        flaky: Arc::clone(&flaky),
    })
    .await;
    let client = reqwest::Client::new();
    let probe = http::probe(&client, &format!("{base}/flaky"))
        .await
        .expect("probe");
    let segments = probe.plan(4);

    let dir = tempfile::tempdir().expect("temp dir");
    let part = dir.path().join("file.part");
    let final_path = dir.path().join("file.bin");

    let progress: Arc<Mutex<HashMap<u64, u64>>> = Arc::new(Mutex::new(HashMap::new()));
    let sink = Arc::clone(&progress);
    let on_progress: ProgressFn = Arc::new(move |update: Progress| {
        sink.lock()
            .expect("lock")
            .insert(update.segment, update.segment_done);
    });

    let error = download(
        &client,
        &probe,
        &segments,
        &part,
        &final_path,
        Arc::clone(&on_progress),
    )
    .await
    .expect_err("first attempt is cut short");
    assert!(matches!(error, HttpError::ShortResponse { .. }));
    assert!(!final_path.exists());

    let stored: Vec<Segment> = {
        let progress = progress.lock().expect("lock");
        segments
            .iter()
            .map(|segment| Segment {
                done_bytes: progress.get(&segment.idx).copied().unwrap_or(0),
                ..*segment
            })
            .collect()
    };

    flaky.store(false, Ordering::SeqCst);
    let resume = http::prepare_resume(&client, &probe.url, &part, &stored, 4)
        .await
        .expect("prepare");
    assert!(!resume.restarted);

    download(
        &client,
        &resume.probe,
        &resume.segments,
        &part,
        &final_path,
        on_progress,
    )
    .await
    .expect("second attempt completes");
    assert_eq!(std::fs::read(&final_path).expect("read"), DATA);
}
