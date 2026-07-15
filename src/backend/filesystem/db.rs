use std::collections::HashMap;
use std::path::Path;

use log::{error, info, warn};
use rusqlite::{Connection, OptionalExtension, params};

use super::parser::{InstanceRecord, RefTuple};
use crate::backend::BackendError;
use crate::backend::references::InstanceReference;

// ---------------------------------------------------------------------------
// Schema / connection
// ---------------------------------------------------------------------------

pub(super) fn recover_db_after_unclean_shutdown(db_path: &Path) -> Result<(), BackendError> {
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

pub(super) fn open_db(db_path: &Path) -> Result<Connection, BackendError> {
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
pub(super) fn migrate_db_schema(conn: &Connection) {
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
pub(super) fn finalize_db_connection(conn: Connection) -> Result<(), BackendError> {
    if let Err(e) = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
        warn!("[FS] finalize: wal_checkpoint(TRUNCATE) failed (non-fatal): {e}");
    }
    close_db_connection(conn)
}

/// Close a per-call connection without checkpointing; the WAL is checkpointed
/// once at shutdown via [`finalize_db_connection`].
pub(super) fn close_db_connection(conn: Connection) -> Result<(), BackendError> {
    match conn.close() {
        Ok(()) => Ok(()),
        Err((_conn, e)) => Err(BackendError(format!("Cannot close SQLite DB: {e}"))),
    }
}

// ---------------------------------------------------------------------------
// Read
// ---------------------------------------------------------------------------

/// The `instances` columns, in the exact order [`instance_from_row`] reads them.
/// Shared by every `SELECT` that maps rows via `instance_from_row` so the column
/// order can never drift out of sync with the row reader.
pub(super) const INSTANCE_COLUMNS: &str = "file_path, patient_id, patient_name, \
    patient_birth_date, patient_sex, study_instance_uid, study_date, study_description, \
    accession_number, series_instance_uid, series_number, modality, series_description, \
    sop_instance_uid, sop_class_uid, instance_number, structure_set_label, structure_set_name, \
    structure_set_date, structure_set_time, rt_plan_label, rt_plan_name, rt_plan_description, \
    rt_plan_date, rt_plan_time, plan_intent, treatment_site, content_date, content_time, \
    dose_type, dose_comment, dose_summation_type, image_position_patient, rows, columns";

/// `SELECT` body for outgoing references of a single SOP instance. Includes an
/// `available` flag (`EXISTS` in `instances`). Bind `?1` to the from-SOP UID.
pub(super) const REFERENCES_FROM_SQL: &str = "SELECT r.from_sop_instance_uid, \
    r.to_sop_instance_uid, r.to_sop_class_uid, r.to_study_instance_uid, r.to_series_instance_uid, \
    r.sequence_tag, r.sequence_name, \
    (i.sop_instance_uid IS NOT NULL), COALESCE(i.modality, '') \
    FROM instance_references r \
    LEFT JOIN instances i ON i.sop_instance_uid = r.to_sop_instance_uid \
    WHERE r.from_sop_instance_uid = ?1";

fn instance_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InstanceRecord> {
    Ok(InstanceRecord {
        file_path: row.get(0)?,
        patient_id: row.get(1)?,
        patient_name: row.get(2)?,
        patient_birth_date: row.get(3)?,
        patient_sex: row.get(4)?,
        study_instance_uid: row.get(5)?,
        study_date: row.get(6)?,
        study_description: row.get(7)?,
        accession_number: row.get(8)?,
        series_instance_uid: row.get(9)?,
        series_number: row.get(10)?,
        modality: row.get(11)?,
        series_description: row.get(12)?,
        sop_instance_uid: row.get(13)?,
        sop_class_uid: row.get(14)?,
        instance_number: row.get(15)?,
        structure_set_label: row.get(16)?,
        structure_set_name: row.get(17)?,
        structure_set_date: row.get(18)?,
        structure_set_time: row.get(19)?,
        rt_plan_label: row.get(20)?,
        rt_plan_name: row.get(21)?,
        rt_plan_description: row.get(22)?,
        rt_plan_date: row.get(23)?,
        rt_plan_time: row.get(24)?,
        plan_intent: row.get(25)?,
        treatment_site: row.get(26)?,
        content_date: row.get(27)?,
        content_time: row.get(28)?,
        dose_type: row.get(29)?,
        dose_comment: row.get(30)?,
        dose_summation_type: row.get(31)?,
        image_position_patient: row.get(32)?,
        rows: row.get(33)?,
        columns: row.get(34)?,
    })
}

fn root_scope_sql() -> &'static str {
    "(file_path = ?1 OR file_path LIKE ?2)"
}

/// Build the `(exact, like_prefix)` parameter pair used to scope a query to the
/// root path itself plus everything beneath it. Pairs with [`root_scope_sql`].
pub(super) fn root_scope_params(root_path_str: &str) -> (String, String) {
    let root_with_sep = format!(
        "{}{}",
        root_path_str.trim_end_matches(['\\', '/']),
        std::path::MAIN_SEPARATOR
    );
    (root_path_str.to_owned(), format!("{root_with_sep}%"))
}

pub(super) fn load_file_mtimes_for_root(
    conn: &Connection,
    root_path_str: &str,
) -> Result<HashMap<String, i64>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT file_path, file_mtime FROM instances WHERE {}",
            root_scope_sql()
        ))
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let map = stmt
        .query_map(params![root_exact, root_prefix], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(map.filter_map(|r| r.ok()).collect())
}

/// Resolve the on-disk path for a SOP Instance UID, scoped to the given root.
///
/// The cache DB is shared across every folder ever opened, so the same
/// `sop_instance_uid` can appear under multiple roots (e.g. after a dataset is
/// moved). Scoping the lookup to the active root ensures we return the file the
/// user is actually browsing rather than a stale row from a previous location.
pub(super) fn file_path_for_sop_in_root(
    conn: &Connection,
    sop_instance_uid: &str,
    root_path_str: &str,
) -> Result<Option<String>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    conn.query_row(
        "SELECT file_path FROM instances \
         WHERE sop_instance_uid = ?1 AND (file_path = ?2 OR file_path LIKE ?3)",
        params![sop_instance_uid, root_exact, root_prefix],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| BackendError(format!("DB query failed: {e}")))
}

/// Resolve `(sop_instance_uid, file_path)` for every instance in a series,
/// scoped to the active root. Lets the filesystem backend read a whole series
/// in a single DB round-trip instead of one path lookup per instance.
pub(super) fn paths_for_series_in_root(
    conn: &Connection,
    study_instance_uid: &str,
    series_instance_uid: &str,
    root_path_str: &str,
) -> Result<Vec<(String, String)>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn
        .prepare(
            "SELECT sop_instance_uid, file_path FROM instances \
             WHERE study_instance_uid = ?1 AND series_instance_uid = ?2 \
               AND (file_path = ?3 OR file_path LIKE ?4)",
        )
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let rows = stmt
        .query_map(
            params![
                study_instance_uid,
                series_instance_uid,
                root_exact,
                root_prefix
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub(super) fn load_all_for_root(
    conn: &Connection,
    root_path_str: &str,
) -> Result<Vec<InstanceRecord>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {INSTANCE_COLUMNS} FROM instances WHERE {} ORDER BY file_path",
            root_scope_sql()
        ))
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let rows = stmt
        .query_map(params![root_exact, root_prefix], instance_from_row)
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

/// Fetch the full record for a single SOP instance under the active root, if
/// present. Used by the reference-closure walk to hydrate each visited node.
pub(super) fn record_for_sop_in_root(
    conn: &Connection,
    sop_instance_uid: &str,
    root_path_str: &str,
) -> Result<Option<InstanceRecord>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    conn.query_row(
        &format!(
            "SELECT {INSTANCE_COLUMNS} FROM instances \
             WHERE sop_instance_uid = ?1 AND (file_path = ?2 OR file_path LIKE ?3)"
        ),
        params![sop_instance_uid, root_exact, root_prefix],
        instance_from_row,
    )
    .optional()
    .map_err(|e| BackendError(format!("DB query failed: {e}")))
}

/// Return the SOP Instance UIDs of instances *present under the active root* that
/// reference `sop_instance_uid` (its incoming references). Used by "Delete tree"
/// to detect shared dependencies that are still needed by an instance outside the
/// deletion set and must therefore be preserved. A reference row whose source
/// instance is not locally present is ignored (it is dangling, not a live need).
pub(super) fn referrers_in_root(
    conn: &Connection,
    sop_instance_uid: &str,
    root_path_str: &str,
) -> Result<Vec<String>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT r.from_sop_instance_uid \
             FROM instance_references r \
             JOIN instances i ON i.sop_instance_uid = r.from_sop_instance_uid \
             WHERE r.to_sop_instance_uid = ?1 AND (i.file_path = ?2 OR i.file_path LIKE ?3)",
        )
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let rows = stmt
        .query_map(params![sop_instance_uid, root_exact, root_prefix], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

/// Fetch every record under a hierarchy `column = value` scope, restricted to the
/// active root. `column` must be a fixed, code-controlled identifier (never user
/// input) as it is interpolated directly into the SQL.
pub(super) fn records_for_scope(
    conn: &Connection,
    column: &str,
    value: &str,
    root_path_str: &str,
) -> Result<Vec<InstanceRecord>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {INSTANCE_COLUMNS} FROM instances \
             WHERE {column} = ?1 AND (file_path = ?2 OR file_path LIKE ?3) \
             ORDER BY study_instance_uid, series_instance_uid, instance_number, file_path"
        ))
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let rows = stmt
        .query_map(params![value, root_exact, root_prefix], instance_from_row)
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub(super) fn query_references(
    conn: &Connection,
    sql: &str,
    uid: &str,
    // Whether an empty endpoint modality may be derived from `to_sop_class_uid`.
    // Only valid for outgoing references, where that class UID describes the
    // endpoint; for incoming references it describes the queried instance itself.
    derive_modality_fallback: bool,
) -> Result<Vec<InstanceReference>, BackendError> {
    let mut stmt = conn.prepare(sql).map_err(|e| BackendError(e.to_string()))?;
    let refs = stmt
        .query_map(params![uid], |row| {
            let to_sop_class_uid: String = row.get(2)?;
            // The indexed modality of the endpoint instance, empty when it is not
            // present locally; optionally derived from the SOP Class UID.
            let mut modality: String = row.get(8)?;
            if modality.is_empty() && derive_modality_fallback {
                modality =
                    crate::backend::modality_from_sop_class_uid(&to_sop_class_uid).to_owned();
            }
            Ok(InstanceReference {
                from_sop_instance_uid: row.get(0)?,
                to_sop_instance_uid: row.get(1)?,
                to_sop_class_uid,
                to_study_instance_uid: row.get(3)?,
                to_series_instance_uid: row.get(4)?,
                sequence_tag: row.get(5)?,
                sequence_name: row.get(6)?,
                available: row.get::<_, bool>(7)?,
                modality,
            })
        })
        .map_err(|e| BackendError(e.to_string()))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(refs)
}

// ---------------------------------------------------------------------------
// Write
// ---------------------------------------------------------------------------

pub(super) fn store_references(
    conn: &Connection,
    from_uid: &str,
    refs: &[RefTuple],
    seq_tag: &str,
    seq_name: &str,
) {
    if let Err(e) = conn.execute(
        "DELETE FROM instance_references \
         WHERE from_sop_instance_uid = ?1 AND sequence_tag = ?2",
        params![from_uid, seq_tag],
    ) {
        error!("[FS] reference DELETE failed: {e}");
    }
    for (to_uid, to_class, to_study, to_series) in refs {
        if let Err(e) = conn.execute(
            "INSERT OR REPLACE INTO instance_references \
             (from_sop_instance_uid, to_sop_instance_uid, to_sop_class_uid, \
              to_study_instance_uid, to_series_instance_uid, \
              sequence_tag, sequence_name) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                from_uid, to_uid, to_class, to_study, to_series, seq_tag, seq_name
            ],
        ) {
            error!("[FS] reference INSERT failed: {e}");
        }
    }
}

pub(super) fn insert_instance(conn: &Connection, rec: &InstanceRecord, mtime: i64) {
    let result = conn.execute(
        "INSERT OR REPLACE INTO instances (\
            file_path, file_mtime, patient_id, patient_name, patient_birth_date, patient_sex, \
            study_instance_uid, study_date, study_description, accession_number, \
            series_instance_uid, series_number, modality, series_description, \
            sop_instance_uid, sop_class_uid, instance_number, \
            structure_set_label, structure_set_name, structure_set_date, structure_set_time, \
            rt_plan_label, rt_plan_name, rt_plan_description, rt_plan_date, rt_plan_time, \
            plan_intent, treatment_site, \
            content_date, content_time, dose_type, dose_comment, dose_summation_type, \
            image_position_patient, rows, columns\
         ) VALUES \
         (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,\
          ?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36)",
        params![
            &rec.file_path,
            mtime,
            &rec.patient_id,
            &rec.patient_name,
            &rec.patient_birth_date,
            &rec.patient_sex,
            &rec.study_instance_uid,
            &rec.study_date,
            &rec.study_description,
            &rec.accession_number,
            &rec.series_instance_uid,
            &rec.series_number,
            &rec.modality,
            &rec.series_description,
            &rec.sop_instance_uid,
            &rec.sop_class_uid,
            &rec.instance_number,
            &rec.structure_set_label,
            &rec.structure_set_name,
            &rec.structure_set_date,
            &rec.structure_set_time,
            &rec.rt_plan_label,
            &rec.rt_plan_name,
            &rec.rt_plan_description,
            &rec.rt_plan_date,
            &rec.rt_plan_time,
            &rec.plan_intent,
            &rec.treatment_site,
            &rec.content_date,
            &rec.content_time,
            &rec.dose_type,
            &rec.dose_comment,
            &rec.dose_summation_type,
            &rec.image_position_patient,
            &rec.rows,
            &rec.columns,
        ],
    );
    if let Err(e) = result {
        error!("[FS] INSERT failed for {}: {e}", rec.file_path);
    }
}

// ---------------------------------------------------------------------------
// Root recency tracking / eviction
// ---------------------------------------------------------------------------

/// Roots not reopened within this many seconds are evicted from the cache.
pub(super) const ROOT_MAX_AGE_SECS: i64 = 90 * 24 * 60 * 60;

/// Record that `root_path_str` was just accessed at `now` (unix secs).
pub(super) fn stamp_root(conn: &Connection, root_path_str: &str, now: i64) {
    if let Err(e) = conn.execute(
        "INSERT OR REPLACE INTO roots (root_path, access_time) VALUES (?1, ?2)",
        params![root_path_str, now],
    ) {
        warn!("[FS] root stamp failed for {root_path_str}: {e}");
    }
}

/// Evict every cached root whose last access is older than `max_age_secs`.
///
/// For each stale root the instances beneath it (and their references) are
/// deleted via the same prefix scope used for reads, then the `roots` row is
/// removed. This is recency-based and never inspects the disk, so it is safe
/// even when the underlying volume is offline. All deletes run in one
/// transaction.
pub(super) fn evict_stale_roots(conn: &Connection, now: i64, max_age_secs: i64) {
    let cutoff = now - max_age_secs;
    let stale: Vec<String> = {
        let mut stmt = match conn.prepare("SELECT root_path FROM roots WHERE access_time < ?1") {
            Ok(s) => s,
            Err(e) => {
                warn!("[FS] eviction prepare failed (non-fatal): {e}");
                return;
            }
        };
        match stmt.query_map(params![cutoff], |row| row.get::<_, String>(0)) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(e) => {
                warn!("[FS] eviction query failed (non-fatal): {e}");
                return;
            }
        }
    };

    if stale.is_empty() {
        return;
    }

    if let Err(e) = conn.execute_batch("BEGIN") {
        warn!("[FS] eviction: BEGIN failed (non-fatal): {e}");
        return;
    }

    let mut removed_instances = 0usize;
    let scoped = format!(
        "SELECT sop_instance_uid FROM instances WHERE {}",
        root_scope_sql()
    );
    for root in &stale {
        let (root_exact, root_prefix) = root_scope_params(root);
        if let Err(e) = conn.execute(
            &format!(
                "DELETE FROM instance_references \
                 WHERE from_sop_instance_uid IN ({scoped})"
            ),
            params![root_exact, root_prefix],
        ) {
            warn!("[FS] eviction: reference delete failed for {root}: {e}");
        }
        match conn.execute(
            &format!("DELETE FROM instances WHERE {}", root_scope_sql()),
            params![root_exact, root_prefix],
        ) {
            Ok(n) => removed_instances += n,
            Err(e) => warn!("[FS] eviction: instance delete failed for {root}: {e}"),
        }
        if let Err(e) = conn.execute("DELETE FROM roots WHERE root_path = ?1", params![root]) {
            warn!("[FS] eviction: roots delete failed for {root}: {e}");
        }
    }

    if let Err(e) = conn.execute_batch("COMMIT") {
        warn!("[FS] eviction: COMMIT failed (non-fatal): {e}");
        let _ = conn.execute_batch("ROLLBACK");
        return;
    }

    info!(
        "[FS] eviction: removed {} stale root(s), {removed_instances} instance row(s)",
        stale.len()
    );
}

// ---------------------------------------------------------------------------
// Delete
// ---------------------------------------------------------------------------

/// Chunk size for `IN (...)` deletes. Kept well below SQLite's default variable
/// limit so the two extra root-scope parameters always fit alongside a chunk.
const DELETE_CHUNK: usize = 400;

/// Delete the given SOP instances from the index in a single transaction: their
/// outgoing reference edges, then their `instances` rows (restricted to the
/// active root). Incoming reference edges are intentionally left in place so a
/// surviving referrer renders the target as unavailable rather than losing the
/// edge. Returns the number of `instances` rows removed.
pub(super) fn delete_sops_in_root_txn(
    conn: &Connection,
    sops: &[String],
    root_path_str: &str,
) -> Result<usize, BackendError> {
    if sops.is_empty() {
        return Ok(0);
    }
    let (root_exact, root_prefix) = root_scope_params(root_path_str);

    conn.execute_batch("BEGIN")
        .map_err(|e| BackendError(format!("delete: BEGIN failed: {e}")))?;

    let mut removed = 0usize;
    let result: Result<(), BackendError> = (|| {
        for chunk in sops.chunks(DELETE_CHUNK) {
            let placeholders = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");

            // Outgoing reference edges keyed by these SOPs. Not root-scoped:
            // `instance_references` rows carry no file_path.
            let chunk_params: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            conn.execute(
                &format!(
                    "DELETE FROM instance_references \
                     WHERE from_sop_instance_uid IN ({placeholders})"
                ),
                chunk_params.as_slice(),
            )
            .map_err(|e| BackendError(format!("delete: reference delete failed: {e}")))?;

            // Instance rows, restricted to the active root.
            let inst_sql = format!(
                "DELETE FROM instances WHERE sop_instance_uid IN ({placeholders}) \
                 AND (file_path = ?{a} OR file_path LIKE ?{b})",
                a = chunk.len() + 1,
                b = chunk.len() + 2
            );
            let mut inst_params = chunk_params;
            inst_params.push(&root_exact);
            inst_params.push(&root_prefix);
            removed += conn
                .execute(&inst_sql, inst_params.as_slice())
                .map_err(|e| BackendError(format!("delete: instance delete failed: {e}")))?;
        }
        Ok(())
    })();

    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| BackendError(format!("delete: COMMIT failed: {e}")))?;
            Ok(removed)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Full `instances` schema (post-migration, i.e. without `attributes_json`),
    /// so `insert_instance` + `load_all_for_root` can be round-tripped.
    fn mem_db_full_schema() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE instances (
                file_path TEXT PRIMARY KEY, file_mtime INTEGER NOT NULL,
                patient_id TEXT NOT NULL, patient_name TEXT NOT NULL,
                patient_birth_date TEXT NOT NULL, patient_sex TEXT NOT NULL,
                study_instance_uid TEXT NOT NULL, study_date TEXT NOT NULL,
                study_description TEXT NOT NULL, accession_number TEXT NOT NULL,
                series_instance_uid TEXT NOT NULL, series_number TEXT NOT NULL,
                modality TEXT NOT NULL, series_description TEXT NOT NULL,
                sop_instance_uid TEXT NOT NULL, sop_class_uid TEXT NOT NULL,
                instance_number TEXT NOT NULL,
                structure_set_label TEXT NOT NULL, structure_set_name TEXT NOT NULL,
                structure_set_date TEXT NOT NULL, structure_set_time TEXT NOT NULL,
                rt_plan_label TEXT NOT NULL, rt_plan_name TEXT NOT NULL,
                rt_plan_description TEXT NOT NULL, rt_plan_date TEXT NOT NULL,
                rt_plan_time TEXT NOT NULL, plan_intent TEXT NOT NULL,
                treatment_site TEXT NOT NULL, content_date TEXT NOT NULL,
                content_time TEXT NOT NULL, dose_type TEXT NOT NULL,
                dose_comment TEXT NOT NULL, dose_summation_type TEXT NOT NULL,
                image_position_patient TEXT NOT NULL, rows TEXT NOT NULL, columns TEXT NOT NULL
            );",
        )
        .unwrap();
        conn
    }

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

    #[test]
    fn insert_then_load_roundtrips_all_columns() {
        // Guards the column mapping after `attributes_json` was removed: every
        // field must survive insert → load unshifted. Each field carries a
        // distinct value so an off-by-one in `instance_from_row` is visible.
        let conn = mem_db_full_schema();
        let rec = InstanceRecord {
            file_path: "/root/img.dcm".to_owned(),
            patient_id: "pid".to_owned(),
            patient_name: "pname".to_owned(),
            patient_birth_date: "1990".to_owned(),
            patient_sex: "M".to_owned(),
            study_instance_uid: "study-uid".to_owned(),
            study_date: "2020".to_owned(),
            study_description: "study-desc".to_owned(),
            accession_number: "acc".to_owned(),
            series_instance_uid: "series-uid".to_owned(),
            series_number: "3".to_owned(),
            modality: "CT".to_owned(),
            series_description: "series-desc".to_owned(),
            sop_instance_uid: "sop-uid".to_owned(),
            sop_class_uid: "sopclass".to_owned(),
            instance_number: "7".to_owned(),
            structure_set_label: "ss-label".to_owned(),
            structure_set_name: "ss-name".to_owned(),
            structure_set_date: "ss-date".to_owned(),
            structure_set_time: "ss-time".to_owned(),
            rt_plan_label: "plan-label".to_owned(),
            rt_plan_name: "plan-name".to_owned(),
            rt_plan_description: "plan-desc".to_owned(),
            rt_plan_date: "plan-date".to_owned(),
            rt_plan_time: "plan-time".to_owned(),
            plan_intent: "intent".to_owned(),
            treatment_site: "site".to_owned(),
            content_date: "c-date".to_owned(),
            content_time: "c-time".to_owned(),
            dose_type: "d-type".to_owned(),
            dose_comment: "d-comment".to_owned(),
            dose_summation_type: "d-sum".to_owned(),
            image_position_patient: "1\\2\\3".to_owned(),
            rows: "512".to_owned(),
            columns: "256".to_owned(),
        };
        insert_instance(&conn, &rec, 42);

        let loaded = load_all_for_root(&conn, "/root").unwrap();
        assert_eq!(loaded.len(), 1);
        let got = &loaded[0];
        // Boundary fields around the removed column and the tail.
        assert_eq!(got.instance_number, "7");
        assert_eq!(got.structure_set_label, "ss-label");
        assert_eq!(got.treatment_site, "site");
        assert_eq!(got.image_position_patient, "1\\2\\3");
        assert_eq!(got.rows, "512");
        assert_eq!(got.columns, "256");
        // A few identity fields to confirm no wholesale shift.
        assert_eq!(got.patient_id, "pid");
        assert_eq!(got.sop_instance_uid, "sop-uid");
        assert_eq!(got.modality, "CT");
    }

    fn mem_db_with_rows(rows: &[(&str, &str)]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE instances (file_path TEXT PRIMARY KEY, sop_instance_uid TEXT NOT NULL);",
        )
        .unwrap();
        for (path, sop) in rows {
            conn.execute(
                "INSERT INTO instances (file_path, sop_instance_uid) VALUES (?1, ?2)",
                params![path, sop],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn file_path_for_sop_prefers_active_root() {
        // Same SOP cached under two locations (the dataset was moved). The row
        // for the old location (A) was inserted first, so an unscoped query
        // would return it. Scoping to root B must return the B path.
        let sep = std::path::MAIN_SEPARATOR;
        let old_path = format!("{sep}data{sep}A{sep}img.dcm");
        let new_path = format!("{sep}data{sep}B{sep}img.dcm");
        let conn = mem_db_with_rows(&[(old_path.as_str(), "1.2.3"), (new_path.as_str(), "1.2.3")]);

        let root_b = format!("{sep}data{sep}B");
        let resolved = file_path_for_sop_in_root(&conn, "1.2.3", &root_b).unwrap();
        assert_eq!(resolved.as_deref(), Some(new_path.as_str()));
    }

    #[test]
    fn file_path_for_sop_missing_in_root_is_none() {
        // The only cached row lives under a different root: the active root has
        // no such instance, so the lookup must yield None (not the stale path).
        let sep = std::path::MAIN_SEPARATOR;
        let old_path = format!("{sep}data{sep}A{sep}img.dcm");
        let conn = mem_db_with_rows(&[(old_path.as_str(), "1.2.3")]);

        let root_b = format!("{sep}data{sep}B");
        let resolved = file_path_for_sop_in_root(&conn, "1.2.3", &root_b).unwrap();
        assert_eq!(resolved, None);
    }

    #[test]
    fn root_scope_prefix_does_not_leak_into_sibling_dirs() {
        // A sibling directory sharing a name prefix ("B" vs "B2") must not be
        // treated as being under root B.
        let sep = std::path::MAIN_SEPARATOR;
        let sibling = format!("{sep}data{sep}B2{sep}img.dcm");
        let conn = mem_db_with_rows(&[(sibling.as_str(), "1.2.3")]);

        let root_b = format!("{sep}data{sep}B");
        let resolved = file_path_for_sop_in_root(&conn, "1.2.3", &root_b).unwrap();
        assert_eq!(resolved, None);
    }

    /// Build an in-memory DB with the columns eviction touches.
    fn mem_db_for_eviction() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE instances (file_path TEXT PRIMARY KEY, sop_instance_uid TEXT NOT NULL);
             CREATE TABLE instance_references (
                from_sop_instance_uid TEXT NOT NULL,
                to_sop_instance_uid   TEXT NOT NULL,
                sequence_tag          TEXT NOT NULL,
                PRIMARY KEY (from_sop_instance_uid, to_sop_instance_uid, sequence_tag));
             CREATE TABLE roots (root_path TEXT PRIMARY KEY, access_time INTEGER NOT NULL);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn evict_stale_roots_removes_only_expired_roots() {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_for_eviction();

        let root_old = format!("{sep}data{sep}old");
        let root_new = format!("{sep}data{sep}new");
        let old_file = format!("{root_old}{sep}img.dcm");
        let new_file = format!("{root_new}{sep}img.dcm");

        conn.execute(
            "INSERT INTO instances (file_path, sop_instance_uid) VALUES (?1, 'sop-old'), (?2, 'sop-new')",
            params![old_file, new_file],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO instance_references (from_sop_instance_uid, to_sop_instance_uid, sequence_tag) \
             VALUES ('sop-old', 'x', 't'), ('sop-new', 'y', 't')",
            [],
        )
        .unwrap();

        let now = 1_000_000_000i64;
        let max_age = ROOT_MAX_AGE_SECS;
        // old root last seen just past the retention window; new root seen now.
        stamp_root(&conn, &root_old, now - max_age - 1);
        stamp_root(&conn, &root_new, now);

        evict_stale_roots(&conn, now, max_age);

        let remaining_files: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT file_path FROM instances ORDER BY file_path")
                .unwrap();
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        assert_eq!(
            remaining_files,
            vec![new_file],
            "only the fresh root's instances survive"
        );

        let remaining_refs: i64 = conn
            .query_row("SELECT COUNT(*) FROM instance_references", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            remaining_refs, 1,
            "orphaned references of the evicted root are gone"
        );

        let remaining_roots: Vec<String> = {
            let mut stmt = conn.prepare("SELECT root_path FROM roots").unwrap();
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        assert_eq!(
            remaining_roots,
            vec![root_new],
            "the evicted root row is removed"
        );
    }

    /// Minimal `InstanceRecord` with only the hierarchy identifiers set; every
    /// other column is empty. Enough to exercise the scope/delete helpers.
    fn rec(file: &str, patient: &str, study: &str, series: &str, sop: &str) -> InstanceRecord {
        InstanceRecord {
            file_path: file.to_owned(),
            patient_id: patient.to_owned(),
            patient_name: String::new(),
            patient_birth_date: String::new(),
            patient_sex: String::new(),
            study_instance_uid: study.to_owned(),
            study_date: String::new(),
            study_description: String::new(),
            accession_number: String::new(),
            series_instance_uid: series.to_owned(),
            series_number: String::new(),
            modality: String::new(),
            series_description: String::new(),
            sop_instance_uid: sop.to_owned(),
            sop_class_uid: String::new(),
            instance_number: String::new(),
            structure_set_label: String::new(),
            structure_set_name: String::new(),
            structure_set_date: String::new(),
            structure_set_time: String::new(),
            rt_plan_label: String::new(),
            rt_plan_name: String::new(),
            rt_plan_description: String::new(),
            rt_plan_date: String::new(),
            rt_plan_time: String::new(),
            plan_intent: String::new(),
            treatment_site: String::new(),
            content_date: String::new(),
            content_time: String::new(),
            dose_type: String::new(),
            dose_comment: String::new(),
            dose_summation_type: String::new(),
            image_position_patient: String::new(),
            rows: String::new(),
            columns: String::new(),
        }
    }

    #[test]
    fn records_for_scope_is_filtered_by_column_and_root() {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_full_schema();
        let root = format!("{sep}data{sep}R");
        let other = format!("{sep}data{sep}Other");
        insert_instance(
            &conn,
            &rec(&format!("{root}{sep}a.dcm"), "p", "st", "se1", "s1"),
            1,
        );
        insert_instance(
            &conn,
            &rec(&format!("{root}{sep}b.dcm"), "p", "st", "se1", "s2"),
            1,
        );
        insert_instance(
            &conn,
            &rec(&format!("{root}{sep}c.dcm"), "p", "st", "se2", "s3"),
            1,
        );
        // Same series UID but under a different root — must be excluded.
        insert_instance(
            &conn,
            &rec(&format!("{other}{sep}d.dcm"), "p", "st", "se1", "s4"),
            1,
        );

        let series = records_for_scope(&conn, "series_instance_uid", "se1", &root).unwrap();
        let sops: Vec<String> = series.iter().map(|r| r.sop_instance_uid.clone()).collect();
        assert_eq!(sops, vec!["s1", "s2"], "series scope, root-restricted");

        let study = records_for_scope(&conn, "study_instance_uid", "st", &root).unwrap();
        assert_eq!(
            study.len(),
            3,
            "study scope covers both series under the root"
        );
    }

    #[test]
    fn referrers_in_root_lists_only_local_referrers() {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_for_eviction();
        let root = format!("{sep}data{sep}R");
        conn.execute(
            "INSERT INTO instances (file_path, sop_instance_uid) VALUES (?1,'struct'),(?2,'plan')",
            params![
                format!("{root}{sep}struct.dcm"),
                format!("{root}{sep}plan.dcm")
            ],
        )
        .unwrap();
        // 'struct' is referenced by a local 'plan' and by a dangling 'ghost'
        // (no such instance row). Only the local referrer must be reported.
        conn.execute(
            "INSERT INTO instance_references (from_sop_instance_uid, to_sop_instance_uid, sequence_tag) \
             VALUES ('plan','struct','t'),('ghost','struct','t')",
            [],
        )
        .unwrap();

        let referrers = referrers_in_root(&conn, "struct", &root).unwrap();
        assert_eq!(referrers, vec!["plan".to_owned()]);
    }

    #[test]
    fn delete_sops_in_root_txn_is_root_scoped_and_keeps_incoming_refs() {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_for_eviction();
        let root_a = format!("{sep}data{sep}A");
        let root_b = format!("{sep}data{sep}B");
        // 'plan' exists under both roots (dataset copied); 'struct' only under A.
        conn.execute(
            "INSERT INTO instances (file_path, sop_instance_uid) VALUES \
             (?1,'plan'),(?2,'plan'),(?3,'struct')",
            params![
                format!("{root_a}{sep}plan.dcm"),
                format!("{root_b}{sep}plan.dcm"),
                format!("{root_a}{sep}struct.dcm")
            ],
        )
        .unwrap();
        // Outgoing edge from 'plan', plus an incoming edge to 'struct' from an
        // external 'dose' that is NOT being deleted.
        conn.execute(
            "INSERT INTO instance_references (from_sop_instance_uid, to_sop_instance_uid, sequence_tag) \
             VALUES ('plan','struct','t'),('dose','struct','t')",
            [],
        )
        .unwrap();

        let removed = delete_sops_in_root_txn(&conn, &["plan".to_owned()], &root_a).unwrap();
        assert_eq!(removed, 1, "only the root-A 'plan' instance row is deleted");

        let plan_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM instances WHERE sop_instance_uid='plan'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plan_rows, 1, "the root-B duplicate of 'plan' survives");

        let plan_out: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM instance_references WHERE from_sop_instance_uid='plan'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plan_out, 0, "outgoing edges of the deleted SOP are removed");

        let dose_ref: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM instance_references WHERE from_sop_instance_uid='dose'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            dose_ref, 1,
            "incoming edge from an undeleted referrer survives"
        );
    }
}
