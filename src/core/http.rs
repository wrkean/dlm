//! HTTP probing and segment planning.

use reqwest::StatusCode;
use reqwest::header::{self, HeaderMap};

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

/// Errors produced while probing.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("server returned HTTP {status} for {url}")]
    Status { status: StatusCode, url: String },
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
        };
        assert!(probe.plan(8).is_empty());
    }
}
