//! Per-download log files.
//!
//! Logs live in the data directory and are named after the downloaded file
//! (without its extension) plus the download's creation date and time:
//! `<stem>-YYYY-MM-DD_HH-MM-SS.log`. The timestamp comes from the download's
//! stable `created_at`, so every event of one download appends to one file.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Directory-relative log file name for a download.
pub fn log_file_name(name: &str, created_at: &str) -> String {
    format!("{}-{}.log", file_stem(name), stamp(created_at))
}

/// Full path of a download's log file.
pub fn log_path(logs_dir: &Path, name: &str, created_at: &str) -> PathBuf {
    logs_dir.join(log_file_name(name, created_at))
}

/// The downloaded file's name without its extension.
pub fn file_stem(name: &str) -> String {
    let name = crate::core::http::sanitize_filename(name).unwrap_or_else(|| "download".to_owned());
    let stem = Path::new(&name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.clone());
    if stem.trim().is_empty() {
        "download".to_owned()
    } else {
        stem
    }
}

/// Turn a stored `created_at` (`YYYY-MM-DDTHH:MM:SSZ`) into the filename stamp.
///
/// Unexpected formats are sanitized rather than rejected, so a log is still
/// written for databases with non-standard timestamps.
pub fn stamp(created_at: &str) -> String {
    let core = created_at.trim().trim_end_matches('Z');
    let bytes = core.as_bytes();
    if core.is_ascii()
        && bytes.len() >= 19
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
    {
        return format!("{}_{}", &core[..10], core[11..19].replace(':', "-"));
    }
    let cleaned: String = core
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-');
    if cleaned.is_empty() {
        "unknown-date".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Append a line to a log, creating the file (and its directory) if needed.
pub fn append(path: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(line.as_bytes())
}

/// Current UTC time as `YYYY-MM-DD HH:MM:SS` for log lines.
pub fn now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    format_utc(seconds)
}

/// Format Unix seconds as a UTC timestamp.
pub fn format_utc(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let remainder = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = remainder / 3_600;
    let minute = (remainder % 3_600) / 60;
    let second = remainder % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// Days since 1970-01-01 to a civil (year, month, day), after Howard Hinnant's
/// `civil_from_days` algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_logs_after_the_file_stem_and_date() {
        assert_eq!(
            log_file_name("movie.mkv", "2026-12-17T14:30:05Z"),
            "movie-2026-12-17_14-30-05.log"
        );
        assert_eq!(
            log_file_name("archive.tar.gz", "2026-01-02T03:04:05Z"),
            "archive.tar-2026-01-02_03-04-05.log"
        );
        assert_eq!(
            log_file_name("no-extension", "2026-01-02T03:04:05Z"),
            "no-extension-2026-01-02_03-04-05.log"
        );
    }

    #[test]
    fn sanitizes_names_and_unexpected_timestamps() {
        assert_eq!(file_stem("../../etc/passwd"), "passwd");
        assert_eq!(
            log_file_name("file.bin", "now"),
            "file-now.log",
            "non-ISO timestamps stay usable"
        );
        assert_eq!(stamp(""), "unknown-date");
    }

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00");
        assert_eq!(format_utc(86_400), "1970-01-02 00:00:00");
        assert_eq!(format_utc(1_000_000_000), "2001-09-09 01:46:40");
    }

    #[test]
    fn appends_to_existing_logs() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("nested/file-2026-12-17_14-30-05.log");
        append(&path, "first\n").expect("first");
        append(&path, "second\n").expect("second");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "first\nsecond\n"
        );
    }
}
