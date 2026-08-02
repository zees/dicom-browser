use std::path::Path;

use log::{info, warn};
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
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;",
    )
    .map_err(|e| BackendError(format!("Cannot set WAL mode: {e}")))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS instances (
            file_path             TEXT PRIMARY KEY,
            file_mtime            INTEGER NOT NULL,
            patient_id            TEXT NOT NULL,
            patient_name          TEXT NOT NULL,
            patient_birth_date    TEXT NOT NULL,
            patient_sex           TEXT NOT NULL,
            study_instance_uid    TEXT NOT NULL,
            study_date            TEXT NOT NULL,
            study_description     TEXT NOT NULL,
            accession_number      TEXT NOT NULL,
            series_instance_uid   TEXT NOT NULL,
            series_number         TEXT NOT NULL,
            modality              TEXT NOT NULL,
            series_description    TEXT NOT NULL,
            sop_instance_uid      TEXT NOT NULL,
            sop_class_uid         TEXT NOT NULL,
            instance_number       TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS roots (
            root_path             TEXT PRIMARY KEY,
            access_time           INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS instance_references (
            from_sop_instance_uid  TEXT NOT NULL,
            to_sop_instance_uid    TEXT NOT NULL,
            to_sop_class_uid       TEXT NOT NULL,
            to_study_instance_uid  TEXT NOT NULL DEFAULT '',
            to_series_instance_uid TEXT NOT NULL DEFAULT '',
            sequence_tag           TEXT NOT NULL,
            sequence_name          TEXT NOT NULL,
            PRIMARY KEY (from_sop_instance_uid, to_sop_instance_uid, sequence_tag)
        );",
    )
    .map_err(|e| BackendError(format!("Cannot init DB schema: {e}")))?;
    Ok(conn)
}

/// One-time schema maintenance: column migrations, secondary indexes, and
/// query-planner statistics. Runs once per backend instance — NOT per
/// connection: the path-separator UPDATE and ANALYZE both scan the entire DB,
/// which is far too expensive for the open-per-call connection model.
/// Best-effort throughout, matching the write helpers below.
/// Reachable from `scan.rs` (`with_db_connection`), outside the `db` module.
pub(in crate::backend::filesystem) fn migrate_db_schema(conn: &Connection) {
    // Migrate instance_references: add study/series columns if absent.
    for col in &["to_study_instance_uid", "to_series_instance_uid"] {
        match conn.execute(
            &format!("ALTER TABLE instance_references ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"),
            [],
        ) {
            Ok(_) | Err(_) => {}
        }
    }

    for col in &[
        "structure_set_label",
        "structure_set_name",
        "structure_set_date",
        "structure_set_time",
        "rt_plan_label",
        "rt_plan_name",
        "rt_plan_description",
        "rt_plan_date",
        "rt_plan_time",
        "plan_intent",
        "treatment_site",
        "content_date",
        "content_time",
        "dose_type",
        "dose_comment",
        "dose_summation_type",
        "image_position_patient",
        "rows",
        "columns",
    ] {
        match conn.execute(
            &format!("ALTER TABLE instances ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"),
            [],
        ) {
            Ok(_) | Err(_) => {}
        }
    }
    // Migrate: drop the legacy `attributes_json` blob column. It is no longer
    // written or read; the attributes shown in the UI are built from the typed
    // columns. Best-effort — on ancient SQLite lacking DROP COLUMN the unused
    // column simply remains (harmless, no code references it).
    if conn
        .execute("ALTER TABLE instances DROP COLUMN attributes_json", [])
        .is_ok()
    {
        info!("[FS] migration: dropped legacy attributes_json column");
    }
    // Migrate: normalize path separators stored in the DB to the OS-native
    // separator so that LIKE queries and exact-match lookups are consistent.
    // On Windows this replaces every '/' in file_path with '\'.
    #[cfg(windows)]
    {
        match conn.execute(
            "UPDATE instances SET file_path = REPLACE(file_path, '/', '\\') WHERE file_path LIKE '%/%'",
            [],
        ) {
            Ok(n) if n > 0 => info!("[FS] migration: normalized {n} path separator(s) in instances"),
            Ok(_) => {}
            Err(e) => warn!("[FS] migration: path separator normalization failed (non-fatal): {e}"),
        }
    }
    // Secondary indexes for the hot lookups: SOP → path (trans-move, viewers,
    // reference resolution), study+series → instances (series/instance
    // queries), and incoming references. Without these every lookup is a full
    // table scan of the shared cache DB.
    if let Err(e) = conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_instances_sop
             ON instances(sop_instance_uid);
         CREATE INDEX IF NOT EXISTS idx_instances_study_series
             ON instances(study_instance_uid, series_instance_uid);
         CREATE INDEX IF NOT EXISTS idx_references_to
             ON instance_references(to_sop_instance_uid);",
    ) {
        warn!("[FS] index creation failed (non-fatal): {e}");
    }
    // Update query-planner statistics so index scans are chosen correctly.
    if let Err(e) = conn.execute_batch("ANALYZE") {
        warn!("[FS] ANALYZE failed (non-fatal): {e}");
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

    #[test]
    fn bundled_sqlite_supports_drop_column() {
        // The attributes_json migration relies on ALTER TABLE ... DROP COLUMN
        // (SQLite >= 3.35). Confirm the bundled engine supports it so the
        // migration is not silently a no-op on this build.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE instances (file_path TEXT PRIMARY KEY, attributes_json TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute("ALTER TABLE instances DROP COLUMN attributes_json", [])
            .expect("bundled SQLite must support DROP COLUMN");
        let has_col: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('instances') WHERE name = 'attributes_json'",
                [],
                |r| Ok(r.get::<_, i64>(0)? > 0),
            )
            .unwrap();
        assert!(!has_col, "attributes_json column should be gone after DROP");
    }
}
