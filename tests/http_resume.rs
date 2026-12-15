//! Integration tests against a local axum server (never the public network).

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect};
use axum::routing::get;

use dlm::core::http::{self, HttpError};

const DATA: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

fn app() -> Router {
    Router::new()
        .route("/file", get(file))
        .route("/no-range", get(no_range))
        .route("/redirect", get(redirect))
        .route("/missing", get(missing))
}

async fn file(headers: HeaderMap) -> impl IntoResponse {
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    match parse_range(range, DATA.len()) {
        Some((start, end)) => (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{}", DATA.len()),
                ),
                (header::ETAG, "\"v1\"".to_owned()),
            ],
            DATA[start..=end].to_vec(),
        )
            .into_response(),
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

async fn base_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app()).await.expect("serve");
    });
    format!("http://{addr}")
}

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
