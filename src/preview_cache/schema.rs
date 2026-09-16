//! Schema creation and connection setup for the preview cache.

use std::path::Path;

use rusqlite::Connection;

use crate::sqlite_cache::open_cache_db;

pub(super) use crate::sqlite_cache::now_secs;

const INIT_SQL: &str = "CREATE TABLE IF NOT EXISTS series_preview (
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
            ON series_preview(last_used_at);
        CREATE TABLE IF NOT EXISTS registration_links (
            archive_key          TEXT NOT NULL,
            sop_instance_uid     TEXT NOT NULL,
            patient_id           TEXT NOT NULL DEFAULT '',
            parse_gen            INTEGER NOT NULL,
            payload              TEXT NOT NULL,
            built_at             INTEGER NOT NULL,
            PRIMARY KEY (archive_key, sop_instance_uid)
        );
        CREATE INDEX IF NOT EXISTS idx_reglinks_patient
            ON registration_links(archive_key, patient_id);
        CREATE TABLE IF NOT EXISTS series_frame (
            archive_key            TEXT NOT NULL,
            series_instance_uid    TEXT NOT NULL,
            patient_id             TEXT NOT NULL DEFAULT '',
            frame_of_reference_uid TEXT NOT NULL DEFAULT '',
            built_at               INTEGER NOT NULL,
            PRIMARY KEY (archive_key, series_instance_uid)
        );
        CREATE INDEX IF NOT EXISTS idx_frame_patient
            ON series_frame(archive_key, patient_id);";

/// Open (creating if needed) the preview cache database.
pub(super) fn open_db(db_path: &Path) -> Result<Connection, String> {
    open_cache_db(db_path, INIT_SQL)
}

/// Log a cache failure without propagating it: a broken cache degrades to
/// "fetch everything", it never blocks the overview.
pub(super) fn soft_fail(op: &str, e: impl std::fmt::Display) {
    crate::sqlite_cache::soft_fail("preview_cache", op, e);
}
