//! Schema creation and connection setup for the instance cache index.

use std::path::Path;

use rusqlite::Connection;

use crate::sqlite_cache::open_cache_db;

pub(super) use crate::sqlite_cache::now_secs;

/// Pixel data never goes into SQLite; the database only indexes the blob
/// files (plan-50 §4.2).
const INIT_SQL: &str = "CREATE TABLE IF NOT EXISTS instance (
            archive_key    TEXT    NOT NULL,
            sop_uid        TEXT    NOT NULL,
            study_uid      TEXT    NOT NULL,
            series_uid     TEXT    NOT NULL,
            sop_class_uid  TEXT    NOT NULL,
            blob           TEXT    NOT NULL,
            bytes          INTEGER NOT NULL,
            stored_at      INTEGER NOT NULL,
            last_access    INTEGER NOT NULL,
            gen            INTEGER NOT NULL,
            PRIMARY KEY (archive_key, sop_uid)
        );
        CREATE INDEX IF NOT EXISTS instance_series
            ON instance(archive_key, series_uid);
        CREATE INDEX IF NOT EXISTS instance_study
            ON instance(archive_key, study_uid);
        CREATE INDEX IF NOT EXISTS instance_access
            ON instance(last_access);";

/// Open (creating if needed) the instance cache index.
pub(super) fn open_db(db_path: &Path) -> Result<Connection, String> {
    open_cache_db(db_path, INIT_SQL)
}
