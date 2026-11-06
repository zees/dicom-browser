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
            as_received    INTEGER NOT NULL DEFAULT 0,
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
    let conn = open_cache_db(db_path, INIT_SQL)?;
    add_as_received(&conn)?;
    Ok(conn)
}

/// `as_received` (plan-74): 1 for a blob that holds the bytes exactly as the
/// archive sent them, 0 for one re-encoded from the parsed object — every
/// row written before the column existed. Added in place rather than by a
/// generation bump, which would throw the whole cache away.
fn add_as_received(conn: &Connection) -> Result<(), String> {
    let has = conn
        .prepare("SELECT 1 FROM pragma_table_info('instance') WHERE name = 'as_received'")
        .and_then(|mut s| s.exists([]))
        .map_err(|e| format!("cannot inspect cache schema: {e}"))?;
    if !has {
        conn.execute_batch(
            "ALTER TABLE instance ADD COLUMN as_received INTEGER NOT NULL DEFAULT 0;",
        )
        .map_err(|e| format!("cannot migrate cache schema: {e}"))?;
    }
    Ok(())
}
