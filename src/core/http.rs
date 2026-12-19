//! HTTP probing and segment planning.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use reqwest::StatusCode;
use reqwest::header::{self, HeaderMap};
use tokio::io::{AsyncSeekExt, AsyncWrite, AsyncWriteExt, BufWriter};
use tokio::task::JoinSet;

use crate::core::types::Segment;

/// What a server told us about a URL before downloading it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// Final URL after redirects.
    pub url: String,
    /// Total size, when the server reports it.
    pub total_bytes: Option<u64>,
    /// Whether byte ranges can be requested.
    pub accepts_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Filename suggested by `Content-Disposition`, if any.
    pub filename: Option<String>,
}

impl Probe {
    /// Segment plan for this probe.
    ///
    /// Range-capable servers get `connections` contiguous segments; others a
    /// single stream. Unknown or zero size yields no segments (the downloader
    /// streams the body as it arrives).
    pub fn plan(&self, connections: u8) -> Vec<Segment> {
        match self.total_bytes {
            None | Some(0) => Vec::new(),
            Some(total) if self.accepts_ranges => plan_segments(total, connections),
            Some(total) => vec![Segment {
                idx: 0,
                start: 0,
                end: total - 1,
                done_bytes: 0,
            }],
        }
    }
}

/// Errors produced while probing or downloading.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("server returned HTTP {status} for {url}")]
    Status { status: StatusCode, url: String },
    #[error("server returned HTTP {status} for range {start}-{end}")]
    RangeNotHonored {
        status: StatusCode,
        start: u64,
        end: u64,
    },
    #[error("server did not report a content length")]
    UnknownLength,
    #[error("transfer ended early: expected {expected} bytes, received {received}")]
    ShortResponse { expected: u64, received: u64 },
    #[error("failed to read or write download data: {0}")]
    Io(#[from] std::io::Error),
    #[error("download task failed: {0}")]
    Task(String),
}

/// Probe `url`: size, range support, validators, and the final URL.
///
/// Uses HEAD first and falls back to a one-byte ranged GET when HEAD is not
/// usable (unsupported method or no content length).
pub async fn probe(client: &reqwest::Client, url: &str) -> Result<Probe, HttpError> {
    let head = client.head(url).send().await?;
    let head_status = head.status();
    if head_status.is_success() {
        let probe = Probe::from_response(&head, false);
        if probe.total_bytes.is_some() {
            return Ok(probe);
        }
    } else if !matches!(
        head_status,
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
    ) {
        return Err(HttpError::Status {
            status: head_status,
            url: url.to_owned(),
        });
    }

    let response = client
        .get(url)
        .header(header::RANGE, "bytes=0-0")
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        return Err(HttpError::Status {
            status,
            url: url.to_owned(),
        });
    }
    Ok(Probe::from_response(&response, true))
}

impl Probe {
    fn from_response(response: &reqwest::Response, range_requested: bool) -> Self {
        let headers = response.headers();
        let header_value =
            |name: header::HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
        let accepts_ranges = header_value(header::ACCEPT_RANGES)
            .is_some_and(|value| value.eq_ignore_ascii_case("bytes"))
            || (range_requested && response.status() == StatusCode::PARTIAL_CONTENT);
        Self {
            url: response.url().to_string(),
            total_bytes: total_bytes_from(headers),
            accepts_ranges,
            etag: header_value(header::ETAG).map(str::to_owned),
            last_modified: header_value(header::LAST_MODIFIED).map(str::to_owned),
            filename: header_value(header::CONTENT_DISPOSITION).and_then(filename_from_disposition),
        }
    }
}

/// Total size: prefer `Content-Range` (a 206 body only carries one byte),
/// then `Content-Length`.
fn total_bytes_from(headers: &HeaderMap) -> Option<u64> {
    if let Some(total) = headers
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit('/').next())
        .filter(|total| *total != "*")
        .and_then(|total| total.parse().ok())
    {
        return Some(total);
    }
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// Extract a filename from a `Content-Disposition` header value.
fn filename_from_disposition(value: &str) -> Option<String> {
    let mut fallback = None;
    for parameter in value.split(';').skip(1) {
        let parameter = parameter.trim();
        if let Some(encoded) = parameter.strip_prefix("filename*=") {
            // RFC 5987: charset'language'percent-encoded
            let encoded = encoded.rsplit('\'').next().unwrap_or(encoded);
            return Some(percent_decode(encoded));
        }
        if let Some(name) = parameter.strip_prefix("filename=") {
            fallback = Some(name.trim_matches('"').to_owned());
        }
    }
    fallback
}

/// Decode `%XX` escapes (lossy for invalid UTF-8).
pub(crate) fn percent_decode(value: &str) -> String {
    if !value.contains('%') {
        return value.to_owned();
    }
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Make a server-provided name safe as a single path component.
pub fn sanitize_filename(name: &str) -> Option<String> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let cleaned: String = name
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_owned();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        None
    } else {
        Some(cleaned)
    }
}

/// Best-effort display name from a URL, magnet, or torrent path.
pub fn derive_name(source: &str) -> String {
    if source.starts_with("magnet:") {
        return "torrent".to_owned();
    }
    let (path, query) = match source.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (source, None),
    };
    // Signed links often carry the real filename in the query string.
    if let Some(query) = query
        && let Some(name) = filename_from_query(query)
    {
        return name;
    }
    let path = path.split('#').next().unwrap_or(path);
    let candidate = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let decoded = percent_decode(candidate);
    sanitize_filename(&decoded).unwrap_or_else(|| "download".to_owned())
}

/// Filename hints from query parameters used by S3/GitHub-style links.
fn filename_from_query(query: &str) -> Option<String> {
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if matches!(key, "response-content-disposition" | "rscd" | "filename") {
            let decoded = percent_decode(&value.replace('+', " "));
            if let Some(name) =
                filename_from_disposition(&decoded).and_then(|name| sanitize_filename(&name))
            {
                return Some(name);
            }
        }
    }
    None
}

/// Split `total` bytes into at most `connections` contiguous segments.
pub fn plan_segments(total: u64, connections: u8) -> Vec<Segment> {
    if total == 0 || connections == 0 {
        return Vec::new();
    }
    let count = u64::from(connections).min(total);
    let chunk = total.div_ceil(count);
    let mut segments = Vec::new();
    for index in 0..count {
        let start = index * chunk;
        if start >= total {
            break;
        }
        let end = (start + chunk - 1).min(total - 1);
        segments.push(Segment {
            idx: segments.len() as u64,
            start,
            end,
            done_bytes: 0,
        });
    }
    segments
}

/// One progress update, emitted after each received chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub segment: u64,
    pub segment_done: u64,
    pub total_done: u64,
}

/// Sink for [`Progress`] updates; must be cheap and non-blocking.
pub type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

/// Download `segments` of `probe.url` into `part_path`, then publish the
/// completed file at `final_path`.
///
/// Existing bytes in `part_path` are kept, so a caller can resume from a
/// previous run by passing segments whose `done_bytes` reflect what is on
/// disk. Each segment is fetched by its own task with a ranged request.
pub async fn download(
    client: &reqwest::Client,
    probe: &Probe,
    segments: &[Segment],
    part_path: &Path,
    final_path: &Path,
    on_progress: ProgressFn,
) -> Result<(), HttpError> {
    if let Some(parent) = final_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let total = probe.total_bytes.ok_or(HttpError::UnknownLength)?;

    if total == 0 {
        tokio::fs::write(part_path, []).await?;
        tokio::fs::rename(part_path, final_path).await?;
        return Ok(());
    }
    if segments.is_empty() {
        return Err(HttpError::UnknownLength);
    }

    // Preallocate so concurrent writers never extend past the file end.
    // Existing content survives (no truncate), which is what resume needs.
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(part_path)
        .await?;
    file.set_len(total).await?;
    drop(file);

    write_meta(
        part_path,
        &PartMeta {
            url: probe.url.clone(),
            etag: probe.etag.clone(),
            last_modified: probe.last_modified.clone(),
            total_bytes: total,
        },
    )
    .await?;

    // Resume starts from what is already on disk.
    let done = Arc::new(AtomicU64::new(
        segments.iter().map(|segment| segment.done_bytes).sum(),
    ));
    let mut tasks = JoinSet::new();
    for segment in segments {
        let client = client.clone();
        let url = probe.url.clone();
        let segment = *segment;
        let part_path = part_path.to_path_buf();
        let done = Arc::clone(&done);
        let on_progress = Arc::clone(&on_progress);
        tasks.spawn(async move {
            download_segment(
                &client,
                &url,
                total,
                segment,
                &part_path,
                &done,
                &on_progress,
            )
            .await
        });
    }

    while let Some(result) = tasks.join_next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tasks.abort_all();
                return Err(error);
            }
            Err(error) if error.is_cancelled() => {}
            Err(error) => return Err(HttpError::Task(error.to_string())),
        }
    }

    // Flush to disk before publishing the file.
    tokio::fs::OpenOptions::new()
        .write(true)
        .open(part_path)
        .await?
        .sync_all()
        .await?;
    tokio::fs::rename(part_path, final_path).await?;
    let _ = tokio::fs::remove_file(meta_path(part_path)).await;
    Ok(())
}

/// Stream the body of `url` into `out` as chunks arrive, for piping.
///
/// Unlike [`download`] this keeps no state: no segments, no resume, no file.
/// Returns the number of bytes written.
pub async fn stream<W: AsyncWrite + Unpin>(
    client: &reqwest::Client,
    url: &str,
    out: &mut W,
) -> Result<u64, HttpError> {
    let mut response = client.get(url).send().await?;
    let status = response.status();
    if !status.is_success() {
        return Err(HttpError::Status {
            status,
            url: url.to_owned(),
        });
    }

    let mut written = 0u64;
    while let Some(chunk) = response.chunk().await? {
        out.write_all(&chunk).await?;
        written += chunk.len() as u64;
    }
    out.flush().await?;
    Ok(written)
}

/// Coalesce network chunks into one file write of up to this many bytes.
///
/// Each write to a [`tokio::fs::File`] is a blocking-pool round trip, so
/// buffering cuts those trips by the chunk-to-buffer ratio. Progress is only
/// reported after a flush, so a persisted offset never runs ahead of disk.
const WRITE_BUFFER_BYTES: usize = 256 * 1024;

async fn download_segment(
    client: &reqwest::Client,
    url: &str,
    total: u64,
    segment: Segment,
    part_path: &Path,
    done: &AtomicU64,
    on_progress: &ProgressFn,
) -> Result<(), HttpError> {
    let already = segment.done_bytes.min(segment.byte_len());
    let begin = segment.start + already;
    if begin > segment.end {
        return Ok(());
    }

    let response = client
        .get(url)
        .header(header::RANGE, format!("bytes={begin}-{}", segment.end))
        .send()
        .await?;
    let status = response.status();
    // A 200 is only safe when this segment is the whole file from offset 0.
    let acceptable = status == StatusCode::PARTIAL_CONTENT
        || (status == StatusCode::OK && begin == 0 && segment.end + 1 == total);
    if !acceptable {
        return Err(HttpError::RangeNotHonored {
            status,
            start: begin,
            end: segment.end,
        });
    }

    let mut file = BufWriter::with_capacity(
        WRITE_BUFFER_BYTES,
        tokio::fs::OpenOptions::new()
            .write(true)
            .open(part_path)
            .await?,
    );
    file.seek(std::io::SeekFrom::Start(begin)).await?;

    let mut written = already;
    let mut pending = 0u64;
    let mut response = response;
    while let Some(chunk) = response.chunk().await? {
        file.write_all(&chunk).await?;
        written += chunk.len() as u64;
        pending += chunk.len() as u64;
        // Flush before reporting progress: a persisted offset must never point
        // past bytes that are still sitting in the buffer.
        if pending >= WRITE_BUFFER_BYTES as u64 {
            file.flush().await?;
            let total_done = done.fetch_add(pending, Ordering::Relaxed) + pending;
            pending = 0;
            on_progress(Progress {
                segment: segment.idx,
                segment_done: written,
                total_done,
            });
        }
    }
    file.flush().await?;
    if pending > 0 {
        let total_done = done.fetch_add(pending, Ordering::Relaxed) + pending;
        on_progress(Progress {
            segment: segment.idx,
            segment_done: written,
            total_done,
        });
    }

    let expected = segment.byte_len();
    if written != expected {
        return Err(HttpError::ShortResponse {
            expected,
            received: written,
        });
    }
    Ok(())
}

/// Validators and size saved beside a `.part` file so a restart can tell
/// whether the remote file is still the same one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PartMeta {
    pub url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub total_bytes: u64,
}

/// Where the metadata for `part_path` lives (`<file>.part.meta`).
pub fn meta_path(part_path: &Path) -> PathBuf {
    let mut name = part_path.as_os_str().to_owned();
    name.push(".meta");
    PathBuf::from(name)
}

async fn write_meta(part_path: &Path, meta: &PartMeta) -> std::io::Result<()> {
    let payload = serde_json::to_vec(meta).map_err(std::io::Error::other)?;
    tokio::fs::write(meta_path(part_path), payload).await
}

async fn read_meta(part_path: &Path) -> Option<PartMeta> {
    let payload = tokio::fs::read(meta_path(part_path)).await.ok()?;
    serde_json::from_slice(&payload).ok()
}

/// Reconciled state for continuing a download after a restart.
#[derive(Debug, Clone)]
pub struct ResumeState {
    pub probe: Probe,
    /// Segments to continue, with `done_bytes` matching what is on disk.
    pub segments: Vec<Segment>,
    /// True when partial data was discarded or the segment plan rebuilt.
    pub restarted: bool,
}

/// Reconcile a stored download with the server and the `.part` file.
///
/// Restarts from scratch when the file changed on the server (ETag or
/// Last-Modified) or the `.part` file is larger than the remote file.
/// Rebuilds the segment plan when the stored segments do not exactly cover
/// the file. Clamps segment progress to the bytes actually present when the
/// `.part` file was truncated.
pub async fn prepare_resume(
    client: &reqwest::Client,
    url: &str,
    part_path: &Path,
    stored_segments: &[Segment],
    connections: u8,
) -> Result<ResumeState, HttpError> {
    let probe = probe(client, url).await?;
    resume_from_probe(probe, part_path, stored_segments, connections).await
}

/// Reconcile a stored download with an already-probed server.
pub async fn resume_from_probe(
    probe: Probe,
    part_path: &Path,
    stored_segments: &[Segment],
    connections: u8,
) -> Result<ResumeState, HttpError> {
    let total = probe.total_bytes.ok_or(HttpError::UnknownLength)?;

    let mut restarted = false;
    if let Some(meta) = read_meta(part_path).await
        && (meta.total_bytes != total || validators_changed(&meta, &probe))
    {
        let _ = tokio::fs::remove_file(part_path).await;
        let _ = tokio::fs::remove_file(meta_path(part_path)).await;
        restarted = true;
    }

    let mut file_len = tokio::fs::metadata(part_path)
        .await
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if file_len > total {
        let _ = tokio::fs::remove_file(part_path).await;
        file_len = 0;
        restarted = true;
    }

    let mut segments = if !restarted && segments_cover(stored_segments, total) {
        stored_segments.to_vec()
    } else {
        if !stored_segments.is_empty() {
            restarted = true;
        }
        probe.plan(connections)
    };

    // Make sure the file is full-size before writers seek into it.
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(part_path)
        .await?;
    file.set_len(total).await?;
    drop(file);

    // Bytes past the old end of a truncated file are gone: reset that progress.
    if file_len < total {
        for segment in &mut segments {
            let available = file_len
                .saturating_sub(segment.start)
                .min(segment.byte_len());
            if segment.done_bytes > available {
                restarted = true;
            }
            segment.done_bytes = segment.done_bytes.min(available);
        }
    }

    Ok(ResumeState {
        probe,
        segments,
        restarted,
    })
}

/// Whether the server's validators differ from the ones saved at start.
fn validators_changed(meta: &PartMeta, probe: &Probe) -> bool {
    match (&meta.etag, &probe.etag) {
        (Some(stored), Some(current)) => stored != current,
        _ => match (&meta.last_modified, &probe.last_modified) {
            (Some(stored), Some(current)) => stored != current,
            _ => false,
        },
    }
}

/// Whether `segments` are contiguous, in order, in bounds, and cover the file.
fn segments_cover(segments: &[Segment], total: u64) -> bool {
    if segments.is_empty() {
        return false;
    }
    let mut expected = 0;
    for (position, segment) in segments.iter().enumerate() {
        if segment.idx != position as u64
            || segment.start != expected
            || segment.end < segment.start
            || segment.done_bytes > segment.byte_len()
        {
            return false;
        }
        expected = segment.end + 1;
    }
    expected == total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_covers(segments: &[Segment], total: u64) {
        assert_eq!(segments.first().map(|segment| segment.start), Some(0));
        assert_eq!(segments.last().map(|segment| segment.end), Some(total - 1));
        for pair in segments.windows(2) {
            assert_eq!(
                pair[1].start,
                pair[0].end + 1,
                "segments must be contiguous"
            );
        }
        for (position, segment) in segments.iter().enumerate() {
            assert_eq!(segment.idx, position as u64);
        }
        assert_eq!(
            segments
                .iter()
                .map(|segment| segment.byte_len())
                .sum::<u64>(),
            total
        );
    }

    #[test]
    fn segments_cover_the_file_exactly() {
        for total in [1, 2, 3, 10, 1000, 1001, 8 * 1024 * 1024 + 17] {
            let segments = plan_segments(total, 8);
            assert!(!segments.is_empty(), "total {total}");
            assert!(segments.len() <= 8, "total {total}");
            assert_covers(&segments, total);
        }
    }

    #[test]
    fn zero_size_has_no_segments() {
        assert!(plan_segments(0, 8).is_empty());
    }

    #[test]
    fn tiny_file_is_one_segment() {
        let segments = plan_segments(1, 8);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].start, 0);
        assert_eq!(segments[0].end, 0);
    }

    #[test]
    fn no_range_support_plans_a_single_stream() {
        let probe = Probe {
            url: "http://example.com/file".to_owned(),
            total_bytes: Some(100),
            accepts_ranges: false,
            etag: None,
            last_modified: None,
            filename: None,
        };
        let segments = probe.plan(8);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].start, 0);
        assert_eq!(segments[0].end, 99);
    }

    #[test]
    fn unknown_size_plans_nothing() {
        let probe = Probe {
            url: "http://example.com/file".to_owned(),
            total_bytes: None,
            accepts_ranges: true,
            etag: None,
            last_modified: None,
            filename: None,
        };
        assert!(probe.plan(8).is_empty());
    }

    #[test]
    fn parses_content_disposition_filenames() {
        assert_eq!(
            filename_from_disposition("attachment; filename=\"file.zip\""),
            Some("file.zip".to_owned())
        );
        assert_eq!(
            filename_from_disposition("attachment; filename=plain.rar"),
            Some("plain.rar".to_owned())
        );
        assert_eq!(filename_from_disposition("inline"), None);
        assert_eq!(
            filename_from_disposition("attachment; filename*=UTF-8''na%C3%AFve%20file.bin"),
            Some("naïve file.bin".to_owned())
        );
    }

    #[test]
    fn sanitizes_server_filenames() {
        assert_eq!(
            sanitize_filename("../../etc/passwd"),
            Some("passwd".to_owned())
        );
        assert_eq!(sanitize_filename("a/b\\c.bin"), Some("c.bin".to_owned()));
        assert_eq!(sanitize_filename(".."), None);
        assert_eq!(sanitize_filename("   "), None);
        assert_eq!(sanitize_filename("name.bin. "), Some("name.bin".to_owned()));
    }

    #[test]
    fn derives_names_from_sources() {
        assert_eq!(derive_name("https://example.com/file.zip"), "file.zip");
        assert_eq!(
            derive_name("https://example.com/file.zip?token=1"),
            "file.zip"
        );
        assert_eq!(derive_name("https://example.com/dir/"), "dir");
        assert_eq!(derive_name("magnet:?xt=urn:btih:abc"), "torrent");
        assert_eq!(derive_name("file.torrent"), "file.torrent");
        assert_eq!(
            derive_name("https://example.com/My%20File.zip"),
            "My File.zip"
        );
        assert_eq!(
            derive_name(
                "https://release-assets.githubusercontent.com/asset/99bbf5d3?sp=r&rscd=attachment%3B+filename%3DTolSetup_v0.1.2.exe&sig=x"
            ),
            "TolSetup_v0.1.2.exe"
        );
        assert_eq!(
            derive_name(
                "https://example.com/a.bin?response-content-disposition=attachment%3B%20filename%3Dreal.bin"
            ),
            "real.bin"
        );
    }

    #[test]
    fn segment_validation_requires_exact_coverage() {
        let segments = plan_segments(100, 4);
        assert!(segments_cover(&segments, 100));
        assert!(!segments_cover(&segments, 101));
        assert!(!segments_cover(&[], 100));

        let mut gapped = segments.clone();
        gapped[2].start += 1;
        assert!(!segments_cover(&gapped, 100));

        let mut out_of_order = segments.clone();
        out_of_order.swap(0, 1);
        assert!(!segments_cover(&out_of_order, 100));

        let mut overdone = segments;
        overdone[0].done_bytes = overdone[0].byte_len() + 1;
        assert!(!segments_cover(&overdone, 100));
    }

    #[test]
    fn validators_detect_changes() {
        let probe = |etag: Option<&str>, last_modified: Option<&str>| Probe {
            url: "http://example.com/file".to_owned(),
            total_bytes: Some(10),
            accepts_ranges: true,
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
            filename: None,
        };
        let meta = PartMeta {
            url: "http://example.com/file".to_owned(),
            etag: Some("\"v1\"".to_owned()),
            last_modified: Some("Mon".to_owned()),
            total_bytes: 10,
        };

        assert!(!validators_changed(
            &meta,
            &probe(Some("\"v1\""), Some("Mon"))
        ));
        assert!(validators_changed(
            &meta,
            &probe(Some("\"v2\""), Some("Mon"))
        ));
        // Falls back to Last-Modified when the server drops the ETag.
        assert!(!validators_changed(&meta, &probe(None, Some("Mon"))));
        assert!(validators_changed(&meta, &probe(None, Some("Tue"))));
        // Nothing to compare against: assume unchanged.
        assert!(!validators_changed(&meta, &probe(None, None)));
    }
}
