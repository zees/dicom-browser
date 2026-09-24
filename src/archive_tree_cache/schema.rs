//! Schema creation and connection setup for the archive tree cache.
//!
//! Three tables, mirroring the two tree levels that are stored plus one row of
//! bookkeeping per archive:
//!
//! - `archive_snapshot` — one row per archive: when it was fetched, whether the
//!   query that produced it was complete, the opaque `probe_state`, and the LRU
//!   axis;
//! - `archive_patient` / `archive_study` — the rows themselves, scoped by
//!   `archive_key` exactly as the other app-level caches scope theirs.
//!
//! The columns that matter are typed; only `attributes` is JSON, so the model
//! types in `backend::model` stay serde-free (as in plan-37's schema).
//!
//! A snapshot is written and replaced **whole**, in one transaction. Nothing
//! incremental is written: a half-updated snapshot is the one state that would
//! let the cache assert something no query ever said.
//!
//! `sort_idx` records the order the query delivered the rows in. Patients are
//! re-sorted by name on merge, but a study list is kept in arrival order, and
//! `merge_patients` appends studies it has not seen — so a snapshot that came
//! back in a different order would reconcile into a tree a rebuild would not
//! have produced. Storing the position is what keeps
//! `a_seeded_tree_reconciles_to_what_a_rebuild_would_produce` honest.

use std::path::Path;

use rusqlite::Connection;

use crate::sqlite_cache::open_cache_db;

pub(super) use crate::sqlite_cache::now_secs;

const INIT_SQL: &str = "
    CREATE TABLE IF NOT EXISTS archive_snapshot (
        archive_key   TEXT PRIMARY KEY,
        snapshot_gen  INTEGER NOT NULL,
        fetched_at    INTEGER NOT NULL,
        complete      INTEGER NOT NULL,
        probe_state   TEXT NOT NULL DEFAULT '',
        last_used_at  INTEGER NOT NULL,
        patient_count INTEGER NOT NULL,
        study_count   INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS archive_patient (
        archive_key  TEXT NOT NULL,
        patient_id   TEXT NOT NULL,
        patient_name TEXT NOT NULL DEFAULT '',
        birth_date   TEXT NOT NULL DEFAULT '',
        sex          TEXT NOT NULL DEFAULT '',
        study_count  INTEGER NOT NULL DEFAULT 0,
        attributes   TEXT NOT NULL DEFAULT '',
        sort_idx     INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (archive_key, patient_id)
    );
    CREATE TABLE IF NOT EXISTS archive_study (
        archive_key       TEXT NOT NULL,
        patient_id        TEXT NOT NULL,
        study_uid         TEXT NOT NULL,
        study_date        TEXT NOT NULL DEFAULT '',
        study_description TEXT NOT NULL DEFAULT '',
        accession_number  TEXT NOT NULL DEFAULT '',
        attributes        TEXT NOT NULL DEFAULT '',
        sort_idx          INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (archive_key, study_uid)
    );
    CREATE INDEX IF NOT EXISTS idx_archive_study_patient
        ON archive_study(archive_key, patient_id);
    CREATE INDEX IF NOT EXISTS idx_archive_snapshot_lru
        ON archive_snapshot(last_used_at);";

/// Open (creating if needed) the archive tree cache database.
pub(super) fn open_db(db_path: &Path) -> Result<Connection, String> {
    open_cache_db(db_path, INIT_SQL)
}

/// Every table, for the sweeps that touch all of them.
pub(super) const TABLES: [&str; 3] = ["archive_snapshot", "archive_patient", "archive_study"];

/// Log a cache failure without propagating it.
pub(super) fn soft_fail(op: &str, e: impl std::fmt::Display) {
    crate::sqlite_cache::soft_fail("archive_tree_cache", op, e);
}
