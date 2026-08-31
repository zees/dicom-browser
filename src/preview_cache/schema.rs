//! Schema creation and connection setup for the preview cache.

use std::path::Path;

use log::warn;
use rusqlite::Connection;

/// Open (creating if needed) the preview cache database.
///
/// WAL plus a busy timeout, for the same reason the filesystem index uses
/// them: several thumbnail workers write concurrently and must wait for the
/// single writer rather than fail with SQLITE_BUSY.
pub(super) fn open_db(db_path: &Path) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create preview cache directory: {e}"))?;
    }
    let conn =
        Connection::open(db_path).map_err(|e| format!("cannot open preview cache DB: {e}"))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;",
    )
    .map_err(|e| format!("cannot configure preview cache DB: {e}"))?;
    init_schema(&conn)?;
    Ok(conn)
}

pub(super) fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS series_preview (
            archive_key          TEXT NOT NULL,
            series_instance_uid  TEXT NOT NULL,
            study_instance_uid   TEXT NOT NULL DEFAULT '',
            patient_id           TEXT NOT NULL DEFAULT '',
            modality             TEXT NOT NULL DEFAULT '',
            series_number        TEXT NOT NULL DEFAULT '',
            series_description   TEXT NOT NULL DEFAULT '',
            series_date          TEXT NOT NULL DEFAULT '',
            series_time          TEXT NOT NULL DEFAULT '',
            study_date           TEXT NOT NULL DEFAULT '',
            study_description    TEXT NOT NULL DEFAULT '',
            instance_count       INTEGER NOT NULL DEFAULT -1,
            thumb_sop_uid        TEXT NOT NULL DEFAULT '',
            thumb_frame          INTEGER NOT NULL DEFAULT 0,
            thumb_w              INTEGER NOT NULL DEFAULT 0,
            thumb_h              INTEGER NOT NULL DEFAULT 0,
            thumb_png            BLOB,
            thumb_state          TEXT NOT NULL,
            thumb_error          TEXT NOT NULL DEFAULT '',
            thumb_gen            INTEGER NOT NULL,
            built_at             INTEGER NOT NULL,
            last_used_at         INTEGER NOT NULL,
            PRIMARY KEY (archive_key, series_instance_uid)
        );
        CREATE INDEX IF NOT EXISTS idx_preview_patient
            ON series_preview(archive_key, patient_id);
        CREATE INDEX IF NOT EXISTS idx_preview_lru
            ON series_preview(last_used_at);",
    )
    .map_err(|e| format!("cannot init preview cache schema: {e}"))
}

/// Seconds since the Unix epoch, saturating at 0 on a clock before 1970.
pub(super) fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Log a cache failure without propagating it: a broken cache degrades to
/// "fetch everything", it never blocks the overview.
pub(super) fn soft_fail(op: &str, e: impl std::fmt::Display) {
    warn!("[preview_cache] {op} failed (non-fatal): {e}");
}
