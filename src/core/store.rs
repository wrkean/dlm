//! SQLite persistence for downloads, queue positions, and HTTP segments.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, params};

use crate::core::types::{Download, Move, NewDownload, Segment, Status};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS downloads (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    source TEXT NOT NULL,
    name TEXT NOT NULL,
    dir TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued',
    queue_pos INTEGER NOT NULL,
    total_bytes INTEGER,
    done_bytes INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    hook TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE TABLE IF NOT EXISTS http_segments (
    download_id INTEGER NOT NULL REFERENCES downloads(id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    "start" INTEGER NOT NULL,
    "end" INTEGER NOT NULL,
    done_bytes INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (download_id, idx)
);
"#;

const SELECT_DOWNLOADS: &str = "SELECT id, kind, source, name, dir, status, queue_pos, \
     total_bytes, done_bytes, error, hook, created_at, updated_at FROM downloads";

/// Errors produced by the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("download {0} not found")]
    NotFound(i64),
    #[error("failed to create data directory {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Persistent queue and transfer state backed by SQLite.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (creating if needed) the database at `path`.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let store = Self {
            conn: Connection::open(path)?,
        };
        store.init()?;
        Ok(store)
    }

    /// Open an ephemeral in-memory database (tests, dry runs).
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let store = Self {
            conn: Connection::open_in_memory()?,
        };
        store.init()?;
        Ok(store)
    }

    fn init(&self) -> Result<(), StoreError> {
        // WAL returns a row, so it needs query_row rather than pragma_update.
        self.conn
            .query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        self.conn.pragma_update(None, "foreign_keys", "ON")?;
        // WAL + NORMAL: durable against app crashes, no fsync per commit.
        self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        self.conn.busy_timeout(std::time::Duration::from_secs(5))?;
        self.conn.execute_batch(SCHEMA)?;
        // Additive migration: databases created before the hook column.
        let has_hook = {
            let mut stmt = self
                .conn
                .prepare("SELECT name FROM pragma_table_info('downloads')")?;
            let names = stmt.query_map([], |row| row.get::<_, String>(0))?;
            names
                .collect::<rusqlite::Result<Vec<_>>>()?
                .iter()
                .any(|name| name == "hook")
        };
        if !has_hook {
            self.conn
                .execute_batch("ALTER TABLE downloads ADD COLUMN hook TEXT")?;
        }
        self.conn.pragma_update(None, "user_version", 2)?;
        Ok(())
    }

    /// Enqueue a download at the back of the queue.
    pub fn add(&self, new: &NewDownload) -> Result<Download, StoreError> {
        let next: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(queue_pos) + 1, 0) FROM downloads",
            [],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO downloads (kind, source, name, dir, queue_pos, hook) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                new.kind.as_str(),
                new.source,
                new.name,
                new.dir.to_string_lossy(),
                next,
                new.hook
            ],
        )?;
        self.get(self.conn.last_insert_rowid())
    }

    /// Fetch one download by id.
    pub fn get(&self, id: i64) -> Result<Download, StoreError> {
        self.conn
            .query_row(
                &format!("{SELECT_DOWNLOADS} WHERE id = ?1"),
                [id],
                download_from_row,
            )
            .optional()?
            .ok_or(StoreError::NotFound(id))
    }

    /// All downloads in queue order.
    pub fn list(&self) -> Result<Vec<Download>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(&format!("{SELECT_DOWNLOADS} ORDER BY queue_pos"))?;
        let rows = stmt.query_map([], download_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The first queued download in queue order, if any.
    ///
    /// Cheaper than `list()` on a long history when the scheduler only needs
    /// the next item to start.
    pub fn next_queued(&self) -> Result<Option<Download>, StoreError> {
        Ok(self
            .conn
            .query_row(
                &format!("{SELECT_DOWNLOADS} WHERE status = 'queued' ORDER BY queue_pos LIMIT 1"),
                [],
                download_from_row,
            )
            .optional()?)
    }

    /// Update status and error text.
    pub fn set_status(
        &self,
        id: i64,
        status: Status,
        error: Option<&str>,
    ) -> Result<(), StoreError> {
        let changed = self.conn.execute(
            "UPDATE downloads SET status = ?2, error = ?3, \
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE id = ?1",
            params![id, status.as_str(), error],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(id));
        }
        Ok(())
    }

    /// Update byte progress; `total_bytes` is kept when `None`.
    pub fn set_progress(
        &self,
        id: i64,
        done_bytes: u64,
        total_bytes: Option<u64>,
    ) -> Result<(), StoreError> {
        let changed = self.conn.execute(
            "UPDATE downloads SET done_bytes = ?2, total_bytes = COALESCE(?3, total_bytes), \
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE id = ?1",
            params![id, done_bytes as i64, total_bytes.map(|value| value as i64)],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(id));
        }
        Ok(())
    }

    /// Rename a download (for example, when the server names the file).
    pub fn set_name(&self, id: i64, name: &str) -> Result<(), StoreError> {
        let changed = self.conn.execute(
            "UPDATE downloads SET name = ?2, \
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE id = ?1",
            params![id, name],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(id));
        }
        Ok(())
    }

    /// Attach or detach a completion script.
    pub fn set_hook(&self, id: i64, hook: Option<&str>) -> Result<(), StoreError> {
        let changed = self.conn.execute(
            "UPDATE downloads SET hook = ?2, \
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE id = ?1",
            params![id, hook],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(id));
        }
        Ok(())
    }

    /// Delete a download (and its segments), keeping the queue contiguous.
    pub fn remove(&mut self, id: i64) -> Result<bool, StoreError> {
        let tx = self.conn.transaction()?;
        let removed = tx.execute("DELETE FROM downloads WHERE id = ?1", [id])? > 0;
        if removed {
            let ids: Vec<i64> = {
                let mut stmt = tx.prepare("SELECT id FROM downloads ORDER BY queue_pos")?;
                let rows = stmt.query_map([], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (position, item) in ids.iter().enumerate() {
                tx.execute(
                    "UPDATE downloads SET queue_pos = ?2 WHERE id = ?1",
                    params![item, position as i64],
                )?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Move a download within the queue and renumber positions contiguously.
    pub fn move_item(&mut self, id: i64, direction: Move) -> Result<(), StoreError> {
        let tx = self.conn.transaction()?;
        let mut ids: Vec<i64> = {
            let mut stmt = tx.prepare("SELECT id FROM downloads ORDER BY queue_pos")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let index = ids
            .iter()
            .position(|candidate| *candidate == id)
            .ok_or(StoreError::NotFound(id))?;
        let last = ids.len().saturating_sub(1);
        let target = match direction {
            Move::Up => index.saturating_sub(1),
            Move::Down => (index + 1).min(last),
            Move::Top => 0,
            Move::Bottom => last,
        };
        if target != index {
            let moved = ids.remove(index);
            ids.insert(target, moved);
            for (position, item) in ids.iter().enumerate() {
                tx.execute(
                    "UPDATE downloads SET queue_pos = ?2 WHERE id = ?1 AND queue_pos != ?2",
                    params![item, position as i64],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Replace the segment plan of an HTTP download.
    pub fn replace_segments(
        &self,
        download_id: i64,
        segments: &[Segment],
    ) -> Result<(), StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM http_segments WHERE download_id = ?1",
            [download_id],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO http_segments (download_id, idx, \"start\", \"end\", done_bytes) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for segment in segments {
                stmt.execute(params![
                    download_id,
                    segment.idx as i64,
                    segment.start as i64,
                    segment.end as i64,
                    segment.done_bytes as i64,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Segments of an HTTP download, ordered by index.
    pub fn list_segments(&self, download_id: i64) -> Result<Vec<Segment>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT idx, \"start\", \"end\", done_bytes FROM http_segments \
             WHERE download_id = ?1 ORDER BY idx",
        )?;
        let rows = stmt.query_map([download_id], |row| {
            Ok(Segment {
                idx: row.get::<_, i64>(0)? as u64,
                start: row.get::<_, i64>(1)? as u64,
                end: row.get::<_, i64>(2)? as u64,
                done_bytes: row.get::<_, i64>(3)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Persist transfer progress for a download and one of its segments in a
    /// single transaction.
    pub fn record_progress(
        &self,
        id: i64,
        idx: u64,
        segment_done: u64,
        total_done: u64,
    ) -> Result<(), StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE downloads SET done_bytes = ?2, \
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE id = ?1",
            params![id, total_done as i64],
        )?;
        tx.execute(
            "UPDATE http_segments SET done_bytes = ?3 WHERE download_id = ?1 AND idx = ?2",
            params![id, idx as i64, segment_done as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record resume progress for one segment.
    pub fn set_segment_progress(
        &self,
        download_id: i64,
        idx: u64,
        done_bytes: u64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE http_segments SET done_bytes = ?3 WHERE download_id = ?1 AND idx = ?2",
            params![download_id, idx as i64, done_bytes as i64],
        )?;
        Ok(())
    }
}

/// Convert a stored TEXT column into a typed enum.
fn parse_value<T: FromStr>(column: &str, raw: String) -> rusqlite::Result<T> {
    raw.parse().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid {column} value: {raw}"),
            )),
        )
    })
}

fn download_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Download> {
    let kind: String = row.get(1)?;
    let status: String = row.get(5)?;
    Ok(Download {
        id: row.get(0)?,
        kind: parse_value("kind", kind)?,
        source: row.get(2)?,
        name: row.get(3)?,
        dir: PathBuf::from(row.get::<_, String>(4)?),
        status: parse_value("status", status)?,
        queue_pos: row.get(6)?,
        total_bytes: row.get::<_, Option<i64>>(7)?.map(|value| value as u64),
        done_bytes: row.get::<_, i64>(8)? as u64,
        error: row.get(9)?,
        hook: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::DownloadKind;

    fn new_download(name: &str) -> NewDownload {
        NewDownload {
            kind: DownloadKind::Http,
            source: format!("https://example.com/{name}"),
            name: name.to_owned(),
            dir: PathBuf::from("/tmp/Downloads"),
            hook: None,
        }
    }

    fn names(store: &Store) -> Vec<String> {
        store
            .list()
            .expect("list")
            .into_iter()
            .map(|download| download.name)
            .collect()
    }

    fn positions(store: &Store) -> Vec<i64> {
        store
            .list()
            .expect("list")
            .into_iter()
            .map(|download| download.queue_pos)
            .collect()
    }

    fn seed(store: &Store, count: usize) -> Vec<i64> {
        (0..count)
            .map(|index| {
                store
                    .add(&new_download(&format!("file-{index}")))
                    .expect("add")
                    .id
            })
            .collect()
    }

    #[test]
    fn add_appends_in_queue_order() {
        let store = Store::open_in_memory().expect("store");
        seed(&store, 3);
        assert_eq!(names(&store), ["file-0", "file-1", "file-2"]);
        assert_eq!(positions(&store), [0, 1, 2]);
    }

    #[test]
    fn move_reorders_and_keeps_positions_contiguous() {
        let mut store = Store::open_in_memory().expect("store");
        let ids = seed(&store, 10);

        store.move_item(ids[5], Move::Up).expect("up");
        assert_eq!(names(&store)[4], "file-5");
        store.move_item(ids[5], Move::Down).expect("down");
        assert_eq!(names(&store)[5], "file-5");
        store.move_item(ids[5], Move::Top).expect("top");
        assert_eq!(names(&store)[0], "file-5");
        store.move_item(ids[5], Move::Bottom).expect("bottom");
        assert_eq!(names(&store)[9], "file-5");
        assert_eq!(positions(&store), (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn queue_order_survives_reopen() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("dlm.db");
        let ids = {
            let mut store = Store::open(&path).expect("store");
            let ids = seed(&store, 3);
            store.move_item(ids[2], Move::Top).expect("top");
            ids
        };
        let store = Store::open(&path).expect("reopen");
        assert_eq!(names(&store), ["file-2", "file-0", "file-1"]);
        assert_eq!(positions(&store), [0, 1, 2]);
        let _ = ids;
    }

    #[test]
    fn status_progress_and_error_are_persisted() {
        let store = Store::open_in_memory().expect("store");
        let id = store.add(&new_download("file")).expect("add").id;

        store
            .set_status(id, Status::Downloading, None)
            .expect("status");
        store.set_progress(id, 512, Some(1024)).expect("progress");

        let download = store.get(id).expect("get");
        assert_eq!(download.status, Status::Downloading);
        assert_eq!(download.done_bytes, 512);
        assert_eq!(download.total_bytes, Some(1024));

        store
            .set_status(id, Status::Error, Some("connection reset"))
            .expect("error");
        assert_eq!(
            store.get(id).expect("get").error.as_deref(),
            Some("connection reset")
        );
    }

    #[test]
    fn remove_renumbers_and_cascades_segments() {
        let mut store = Store::open_in_memory().expect("store");
        let ids = seed(&store, 3);
        store
            .replace_segments(
                ids[1],
                &[Segment {
                    idx: 0,
                    start: 0,
                    end: 9,
                    done_bytes: 5,
                }],
            )
            .expect("segments");

        assert!(store.remove(ids[1]).expect("remove"));
        assert_eq!(names(&store), ["file-0", "file-2"]);
        assert_eq!(positions(&store), [0, 1]);
        assert!(store.list_segments(ids[1]).expect("segments").is_empty());
        assert!(matches!(store.get(ids[1]), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn segments_roundtrip_with_progress() {
        let store = Store::open_in_memory().expect("store");
        let id = store.add(&new_download("file")).expect("add").id;
        let segments = [
            Segment {
                idx: 0,
                start: 0,
                end: 499,
                done_bytes: 100,
            },
            Segment {
                idx: 1,
                start: 500,
                end: 999,
                done_bytes: 0,
            },
        ];

        store.replace_segments(id, &segments).expect("replace");
        store.set_segment_progress(id, 1, 42).expect("progress");

        let stored = store.list_segments(id).expect("list");
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0], segments[0]);
        assert_eq!(stored[1].done_bytes, 42);
    }

    #[test]
    fn persists_a_completion_hook() {
        let store = Store::open_in_memory().expect("store");
        let id = store
            .add(&NewDownload {
                hook: Some("/tmp/hook.sh".to_owned()),
                ..new_download("file")
            })
            .expect("add")
            .id;
        assert_eq!(
            store.get(id).expect("get").hook.as_deref(),
            Some("/tmp/hook.sh")
        );
    }

    #[test]
    fn migrates_a_database_without_the_hook_column() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("dlm.db");
        {
            let conn = Connection::open(&path).expect("raw db");
            conn.execute_batch(
                "CREATE TABLE downloads (
                    id INTEGER PRIMARY KEY,
                    kind TEXT NOT NULL,
                    source TEXT NOT NULL,
                    name TEXT NOT NULL,
                    dir TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'queued',
                    queue_pos INTEGER NOT NULL,
                    total_bytes INTEGER,
                    done_bytes INTEGER NOT NULL DEFAULT 0,
                    error TEXT,
                    created_at TEXT NOT NULL DEFAULT 'now',
                    updated_at TEXT NOT NULL DEFAULT 'now'
                );",
            )
            .expect("old schema");
        }

        let store = Store::open(&path).expect("open migrates");
        let id = store.add(&new_download("file")).expect("add").id;
        assert_eq!(store.get(id).expect("get").hook, None);
    }

    #[test]
    fn renames_a_download() {
        let store = Store::open_in_memory().expect("store");
        let id = store.add(&new_download("old.bin")).expect("add").id;
        store.set_name(id, "new.bin").expect("rename");
        assert_eq!(store.get(id).expect("get").name, "new.bin");
        assert!(matches!(
            store.set_name(99, "x"),
            Err(StoreError::NotFound(99))
        ));
    }

    #[test]
    fn record_progress_updates_download_and_segment_together() {
        let store = Store::open_in_memory().expect("store");
        let id = store.add(&new_download("file")).expect("add").id;
        store
            .replace_segments(
                id,
                &[Segment {
                    idx: 0,
                    start: 0,
                    end: 99,
                    done_bytes: 0,
                }],
            )
            .expect("segments");

        store.record_progress(id, 0, 40, 40).expect("progress");

        assert_eq!(store.get(id).expect("get").done_bytes, 40);
        assert_eq!(store.list_segments(id).expect("segments")[0].done_bytes, 40);
    }

    #[test]
    fn next_queued_picks_the_first_queued_in_order() {
        let store = Store::open_in_memory().expect("store");
        let first = store.add(&new_download("first")).expect("add").id;
        let second = store.add(&new_download("second")).expect("add").id;
        let third = store.add(&new_download("third")).expect("add").id;
        assert_eq!(
            store.next_queued().expect("next").map(|d| d.id),
            Some(first)
        );

        store
            .set_status(second, Status::Downloading, None)
            .expect("status");
        store
            .set_status(first, Status::Paused, None)
            .expect("status");
        assert_eq!(
            store.next_queued().expect("next").map(|d| d.id),
            Some(third)
        );

        store
            .set_status(third, Status::Completed, None)
            .expect("status");
        assert!(store.next_queued().expect("next").is_none());
    }

    #[test]
    fn moving_a_missing_download_is_not_found() {
        let mut store = Store::open_in_memory().expect("store");
        assert!(matches!(
            store.move_item(99, Move::Up),
            Err(StoreError::NotFound(99))
        ));
    }
}
