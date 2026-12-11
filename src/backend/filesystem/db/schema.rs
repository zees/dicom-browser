use std::path::Path;

use log::{debug, info, warn};
use rusqlite::Connection;

use crate::backend::BackendError;

// ---------------------------------------------------------------------------
// Schema / connection
// ---------------------------------------------------------------------------

/// Reachable from `scan.rs` (`FilesystemBackend::new`), outside the `db` module.
pub(in crate::backend::filesystem) fn recover_db_after_unclean_shutdown(
    db_path: &Path,
) -> Result<(), BackendError> {
    let wal_path = db_path.with_file_name(format!(
        "{}-wal",
        db_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("filesystem_cache.db")
    ));
    let shm_path = db_path.with_file_name(format!(
        "{}-shm",
        db_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("filesystem_cache.db")
    ));

    let wal_exists = wal_path.exists();
    let shm_exists = shm_path.exists();
    if !wal_exists && !shm_exists {
        return Ok(());
    }

    warn!(
        "[FS] recovery: detected leftover SQLite sidecar(s) wal={}, shm={} for {:?}",
        wal_exists, shm_exists, db_path
    );

    if !db_path.exists() {
        // If the base DB file is gone, sidecars are stale and can be removed.
        if wal_exists {
            let _ = std::fs::remove_file(&wal_path);
        }
        if shm_exists {
            let _ = std::fs::remove_file(&shm_path);
        }
        return Ok(());
    }

    let conn = Connection::open(db_path)
        .map_err(|e| BackendError(format!("Cannot open SQLite DB for recovery: {e}")))?;
    finalize_db_connection(conn)?;
    info!(
        "[FS] recovery: completed checkpoint+close for {:?}",
        db_path
    );
    Ok(())
}

/// Reachable from `scan.rs` (`with_db_connection`) and `backend_impl.rs`
/// (`shutdown`), outside the `db` module.
pub(in crate::backend::filesystem) fn open_db(db_path: &Path) -> Result<Connection, BackendError> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| BackendError(format!("Cannot create DB directory: {e}")))?;
    }
    let conn = Connection::open(db_path)
        .map_err(|e| BackendError(format!("Cannot open SQLite DB: {e}")))?;
    // WAL is persistent in the DB file; synchronous and busy_timeout are
    // per-connection. The busy timeout makes concurrent connections (shard
    // workers, parallel scans) wait for the single writer instead of failing
    // immediately with SQLITE_BUSY.
    // cache_size: the default page cache (~2 MiB) is tiny against an index of
    // hundreds of MB; a scan's reference inserts land on random index pages
    // and would re-read nearly every one of them (plan-84 §1). Negative = KiB.
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000; \
         PRAGMA cache_size=-65536;",
    )
    .map_err(|e| BackendError(format!("Cannot set WAL mode: {e}")))?;
    create_schema(&conn).map_err(|e| BackendError(format!("Cannot init DB schema: {e}")))?;
    Ok(conn)
}

/// The `instances` table: one row per indexed file of the root.
const INSTANCES_SQL: &str = "
    CREATE TABLE IF NOT EXISTS instances (
        file_path              TEXT PRIMARY KEY,
        file_mtime             INTEGER NOT NULL,
        patient_id             TEXT NOT NULL,
        patient_name           TEXT NOT NULL,
        patient_birth_date     TEXT NOT NULL,
        patient_sex            TEXT NOT NULL,
        study_instance_uid     TEXT NOT NULL,
        study_date             TEXT NOT NULL,
        study_description      TEXT NOT NULL,
        accession_number       TEXT NOT NULL,
        series_instance_uid    TEXT NOT NULL,
        series_number          TEXT NOT NULL,
        modality               TEXT NOT NULL,
        series_description     TEXT NOT NULL,
        sop_instance_uid       TEXT NOT NULL,
        sop_class_uid          TEXT NOT NULL,
        instance_number        TEXT NOT NULL,
        structure_set_label    TEXT NOT NULL DEFAULT '',
        structure_set_name     TEXT NOT NULL DEFAULT '',
        structure_set_date     TEXT NOT NULL DEFAULT '',
        structure_set_time     TEXT NOT NULL DEFAULT '',
        rt_plan_label          TEXT NOT NULL DEFAULT '',
        rt_plan_name           TEXT NOT NULL DEFAULT '',
        rt_plan_description    TEXT NOT NULL DEFAULT '',
        rt_plan_date           TEXT NOT NULL DEFAULT '',
        rt_plan_time           TEXT NOT NULL DEFAULT '',
        plan_intent            TEXT NOT NULL DEFAULT '',
        treatment_site         TEXT NOT NULL DEFAULT '',
        content_date           TEXT NOT NULL DEFAULT '',
        content_time           TEXT NOT NULL DEFAULT '',
        dose_type              TEXT NOT NULL DEFAULT '',
        dose_comment           TEXT NOT NULL DEFAULT '',
        dose_summation_type    TEXT NOT NULL DEFAULT '',
        image_position_patient TEXT NOT NULL DEFAULT '',
        rows                   TEXT NOT NULL DEFAULT '',
        columns                TEXT NOT NULL DEFAULT ''
    );
    -- SOP -> path (trans-move, viewers, reference resolution) and
    -- study+series -> instances (series/instance queries).
    CREATE INDEX IF NOT EXISTS idx_instances_sop ON instances(sop_instance_uid);
    CREATE INDEX IF NOT EXISTS idx_instances_study_series
        ON instances(study_instance_uid, series_instance_uid);
    -- The root this index describes, and when it was last opened (retention
    -- sweep, `index_files`). Exactly one row.
    CREATE TABLE IF NOT EXISTS meta (
        id             INTEGER PRIMARY KEY CHECK (id = 1),
        root_path      TEXT NOT NULL,
        created_at     INTEGER NOT NULL,
        last_opened_at INTEGER NOT NULL
    );";

/// References, compact (plan-84 §3): a derived image or SEG lists hundreds of
/// targets, so each UID is stored once in `ref_uid` and an edge is three
/// integers. The class/study/series of a target are facts about the target,
/// so they live on its `ref_uid` row, not on every edge pointing at it.
///
/// `instance_references` is a read-only view with the shape of the old table,
/// so readers (and ad-hoc SQL against an index) keep their queries; SQLite
/// flattens it into the joins. Writes go to the tables (`write.rs`).
const REFERENCES_SQL: &str = "
    CREATE TABLE IF NOT EXISTS ref_uid (
        id         INTEGER PRIMARY KEY,
        uid        TEXT NOT NULL UNIQUE,
        class_uid  TEXT NOT NULL DEFAULT '',
        study_uid  TEXT NOT NULL DEFAULT '',
        series_uid TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE IF NOT EXISTS ref_seq (
        id   INTEGER PRIMARY KEY,
        tag  TEXT NOT NULL,
        name TEXT NOT NULL,
        UNIQUE (tag, name)
    );
    CREATE TABLE IF NOT EXISTS ref_edge (
        from_id INTEGER NOT NULL,
        to_id   INTEGER NOT NULL,
        seq_id  INTEGER NOT NULL,
        PRIMARY KEY (from_id, to_id, seq_id)
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS idx_ref_edge_to ON ref_edge(to_id, from_id);
    CREATE VIEW IF NOT EXISTS instance_references AS
        SELECT f.uid        AS from_sop_instance_uid,
               t.uid        AS to_sop_instance_uid,
               t.class_uid  AS to_sop_class_uid,
               t.study_uid  AS to_study_instance_uid,
               t.series_uid AS to_series_instance_uid,
               q.tag        AS sequence_tag,
               q.name       AS sequence_name
        FROM ref_edge e
        JOIN ref_uid f ON f.id = e.from_id
        JOIN ref_uid t ON t.id = e.to_id
        JOIN ref_seq q ON q.id = e.seq_id;";

/// Create every table, index and view of a root index (idempotent).
pub(in crate::backend::filesystem) fn create_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(INSTANCES_SQL)?;
    create_reference_schema(conn)
}

/// Only the reference tables and their view: for tests that build a reduced
/// `instances` table of their own.
pub(in crate::backend::filesystem) fn create_reference_schema(
    conn: &Connection,
) -> rusqlite::Result<()> {
    conn.execute_batch(REFERENCES_SQL)
}

/// Schema version this build writes, kept in the database itself (`PRAGMA
/// user_version`) so it travels with the file: a deleted, restored or freshly
/// created DB is judged by what it actually is, never by a setting.
///
/// Version 1 is the per-root layout of plan-84 ([`create_schema`]). A future
/// change bumps it and adds an `if version < N` step to [`migrate_db_schema`].
pub(in crate::backend::filesystem) const SCHEMA_VERSION: i64 = 1;

/// Bring the database up to [`SCHEMA_VERSION`] and refresh planner statistics.
///
/// Runs once per backend instance (a `Once` in `with_db_connection`); a
/// migration step runs once per *database*, only while `user_version` is
/// below it (plan-84 §1). A DB from a newer build is left alone.
/// Best-effort throughout, matching the write helpers.
/// Reachable from `scan.rs` (`with_db_connection`), outside the `db` module.
pub(in crate::backend::filesystem) fn migrate_db_schema(conn: &Connection) {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or_else(|e| {
            warn!("[FS] reading schema version failed (non-fatal): {e}");
            0
        });
    // Version 0 is a database `open_db` just created with the current
    // schema: there is nothing to migrate, only the version to record.
    if version < SCHEMA_VERSION {
        if let Err(e) = conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}")) {
            warn!("[FS] storing schema version failed (non-fatal): {e}");
        } else {
            debug!("[FS] schema version {version} -> {SCHEMA_VERSION}");
        }
    }
    // Planner statistics: `optimize` re-analyses only tables whose statistics
    // are missing or stale (0x10000: consider every table, not just those this
    // connection queried), with a bounded sample, instead of a full `ANALYZE`
    // that reads every index of the DB on each open.
    if let Err(e) = conn.execute_batch("PRAGMA analysis_limit=1000; PRAGMA optimize=0x10002;") {
        warn!("[FS] PRAGMA optimize failed (non-fatal): {e}");
    }
}

/// Checkpoint the WAL into the main DB file and close. Used at shutdown and
/// startup recovery only — a TRUNCATE checkpoint takes an exclusive lock and
/// fsyncs, so per-call closes use [`close_db_connection`] instead.
/// Reachable from `backend_impl.rs` (`shutdown`), outside the `db` module.
pub(in crate::backend::filesystem) fn finalize_db_connection(
    conn: Connection,
) -> Result<(), BackendError> {
    if let Err(e) = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
        warn!("[FS] finalize: wal_checkpoint(TRUNCATE) failed (non-fatal): {e}");
    }
    close_db_connection(conn)
}

/// Close a per-call connection without checkpointing; the WAL is checkpointed
/// once at shutdown via [`finalize_db_connection`].
/// Reachable from `scan.rs` (`with_db_connection`), outside the `db` module.
pub(in crate::backend::filesystem) fn close_db_connection(
    conn: Connection,
) -> Result<(), BackendError> {
    match conn.close() {
        Ok(()) => Ok(()),
        Err((_conn, e)) => Err(BackendError(format!("Cannot close SQLite DB: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    /// Removes the test's directory when dropped. Bind as `let (_dir, conn)`:
    /// `conn` is dropped first, so the file is closed before the delete.
    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fresh_db() -> (TempDir, Connection) {
        let dir = std::env::temp_dir().join(format!("dcmb-schema-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_db(&dir.join("index.db")).unwrap();
        (TempDir(dir), conn)
    }

    #[test]
    fn a_new_database_gets_the_current_schema_version() {
        let (_dir, conn) = fresh_db();
        assert_eq!(user_version(&conn), 0);
        migrate_db_schema(&conn);
        assert_eq!(user_version(&conn), SCHEMA_VERSION);
        // Opening again keeps it.
        migrate_db_schema(&conn);
        assert_eq!(user_version(&conn), SCHEMA_VERSION);
    }

    #[test]
    fn database_from_a_newer_build_is_left_alone() {
        let (_dir, conn) = fresh_db();
        conn.execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 5))
            .unwrap();
        migrate_db_schema(&conn);
        assert_eq!(user_version(&conn), SCHEMA_VERSION + 5);
    }

    /// The `instance_references` view must resolve through the indexes in both
    /// directions: a full scan of `ref_edge` per lookup is exactly the cost
    /// plan-84 removes.
    #[test]
    fn reference_view_lookups_use_the_indexes() {
        let (_dir, conn) = fresh_db();
        let plan = |sql: &str| -> String {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            stmt.query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect::<Vec<_>>()
                .join(" | ")
        };
        for sql in [
            "SELECT * FROM instance_references WHERE from_sop_instance_uid = 'x'",
            "SELECT * FROM instance_references WHERE to_sop_instance_uid = 'x'",
        ] {
            let p = plan(sql);
            assert!(!p.contains("SCAN e"), "{sql}: {p}");
            assert!(!p.contains("SCAN ref_edge"), "{sql}: {p}");
        }
    }
}
