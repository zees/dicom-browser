use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection};

use crate::backend::BackendError;
use crate::backend::references::InstanceReference;
use super::parser::{InstanceRecord, RefTuple};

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

    eprintln!(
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
    eprintln!("[FS] recovery: completed checkpoint+close for {:?}", db_path);
    Ok(())
}

pub(super) fn open_db(db_path: &Path) -> Result<Connection, BackendError> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| BackendError(format!("Cannot create DB directory: {e}")))?;
    }
    let conn = Connection::open(db_path)
        .map_err(|e| BackendError(format!("Cannot open SQLite DB: {e}")))?;
    eprintln!("[FS] open_db: {:?}", db_path);
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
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
            instance_number       TEXT NOT NULL,
            attributes_json       TEXT NOT NULL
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

    // Migrate instance_references: add study/series columns if absent.
    for col in &["to_study_instance_uid", "to_series_instance_uid"] {
        match conn.execute(
            &format!("ALTER TABLE instance_references ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"),
            [],
        ) {
            Ok(_) => eprintln!("[FS] migration: added instance_references.{col}"),
            Err(e) => eprintln!("[FS] migration: instance_references.{col} skipped ({e})"),
        }
    }

    eprintln!("[FS] open_db: CREATE TABLE OK, running migrations");
    for col in &[
        "structure_set_label", "structure_set_name",
        "structure_set_date",  "structure_set_time",
        "rt_plan_label",       "rt_plan_name",
        "rt_plan_description", "rt_plan_date", "rt_plan_time",
        "plan_intent",         "treatment_site",
        "content_date",        "content_time",
        "dose_type",           "dose_comment",  "dose_summation_type",
        "image_position_patient", "rows",        "columns",
    ] {
        match conn.execute(
            &format!("ALTER TABLE instances ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"),
            [],
        ) {
            Ok(_) => eprintln!("[FS] migration: added column {col}"),
            Err(e) => eprintln!("[FS] migration: column {col} skipped ({e})"),
        }
    }
    eprintln!("[FS] open_db: done");
    // Migrate: normalize path separators stored in the DB to the OS-native
    // separator so that LIKE queries and exact-match lookups are consistent.
    // On Windows this replaces every '/' in file_path with '\'.
    #[cfg(windows)]
    {
        match conn.execute(
            "UPDATE instances SET file_path = REPLACE(file_path, '/', '\\') WHERE file_path LIKE '%/%'",
            [],
        ) {
            Ok(n) if n > 0 => eprintln!("[FS] migration: normalized {n} path separator(s) in instances"),
            Ok(_) => {}
            Err(e) => eprintln!("[FS] migration: path separator normalization failed (non-fatal): {e}"),
        }
    }
    // Update query-planner statistics so index scans are chosen correctly.
    if let Err(e) = conn.execute_batch("ANALYZE") {
        eprintln!("[FS] ANALYZE failed (non-fatal): {e}");
    }
    Ok(conn)
}

pub(super) fn finalize_db_connection(conn: Connection) -> Result<(), BackendError> {
    if let Err(e) = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
        eprintln!("[FS] finalize: wal_checkpoint(TRUNCATE) failed (non-fatal): {e}");
    }

    match conn.close() {
        Ok(()) => Ok(()),
        Err((_conn, e)) => Err(BackendError(format!("Cannot close SQLite DB: {e}"))),
    }
}

// ---------------------------------------------------------------------------
// Read
// ---------------------------------------------------------------------------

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
        attributes_json: row.get(16)?,
        structure_set_label: row.get(17)?,
        structure_set_name: row.get(18)?,
        structure_set_date: row.get(19)?,
        structure_set_time: row.get(20)?,
        rt_plan_label: row.get(21)?,
        rt_plan_name: row.get(22)?,
        rt_plan_description: row.get(23)?,
        rt_plan_date: row.get(24)?,
        rt_plan_time: row.get(25)?,
        plan_intent: row.get(26)?,
        treatment_site: row.get(27)?,
        content_date: row.get(28)?,
        content_time: row.get(29)?,
        dose_type: row.get(30)?,
        dose_comment: row.get(31)?,
        dose_summation_type: row.get(32)?,
        image_position_patient: row.get(33)?,
        rows: row.get(34)?,
        columns: row.get(35)?,
    })
}

fn root_scope_sql() -> &'static str {
    "(file_path = ?1 OR file_path LIKE ?2)"
}

pub(super) fn load_file_mtimes_for_root(
    conn: &Connection,
    root_path_str: &str,
) -> Result<HashMap<String, i64>, BackendError> {
    let root_with_sep = format!("{}{}", root_path_str.trim_end_matches(['\\', '/']), std::path::MAIN_SEPARATOR);
    let root_prefix = format!("{}%", root_with_sep);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT file_path, file_mtime FROM instances WHERE {}",
            root_scope_sql()
        ))
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let map = stmt
        .query_map(params![root_path_str, root_prefix], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(map.filter_map(|r| r.ok()).collect())
}

pub(super) fn load_all_for_root(
    conn: &Connection,
    root_path_str: &str,
) -> Result<Vec<InstanceRecord>, BackendError> {
    let root_with_sep = format!("{}{}", root_path_str.trim_end_matches(['\\', '/']), std::path::MAIN_SEPARATOR);
    let root_prefix = format!("{}%", root_with_sep);
    let mut stmt = conn
        .prepare(
            &format!(
                "SELECT file_path, patient_id, patient_name, patient_birth_date, patient_sex,
                        study_instance_uid, study_date, study_description, accession_number,
                        series_instance_uid, series_number, modality, series_description,
                        sop_instance_uid, sop_class_uid, instance_number, attributes_json,
                        structure_set_label, structure_set_name, structure_set_date, structure_set_time,
                        rt_plan_label, rt_plan_name, rt_plan_description, rt_plan_date, rt_plan_time,
                        plan_intent, treatment_site,
                        content_date, content_time, dose_type, dose_comment, dose_summation_type,
                        image_position_patient, rows, columns
                 FROM instances
                 WHERE {}
                 ORDER BY file_path",
                root_scope_sql()
            ),
        )
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let rows = stmt
        .query_map(params![root_path_str, root_prefix], instance_from_row)
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub(super) fn query_references(
    conn: &Connection,
    sql: &str,
    uid: &str,
) -> Result<Vec<InstanceReference>, BackendError> {
    let mut stmt = conn.prepare(sql).map_err(|e| BackendError(e.to_string()))?;
    let refs = stmt
        .query_map(params![uid], |row| {
            Ok(InstanceReference {
                from_sop_instance_uid:  row.get(0)?,
                to_sop_instance_uid:    row.get(1)?,
                to_sop_class_uid:       row.get(2)?,
                to_study_instance_uid:  row.get(3)?,
                to_series_instance_uid: row.get(4)?,
                sequence_tag:           row.get(5)?,
                sequence_name:          row.get(6)?,
                available:              row.get::<_, bool>(7)?,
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
        eprintln!("[FS] reference DELETE failed: {e}");
    }
    for (to_uid, to_class, to_study, to_series) in refs {
        if let Err(e) = conn.execute(
            "INSERT OR REPLACE INTO instance_references \
             (from_sop_instance_uid, to_sop_instance_uid, to_sop_class_uid, \
              to_study_instance_uid, to_series_instance_uid, \
              sequence_tag, sequence_name) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![from_uid, to_uid, to_class, to_study, to_series, seq_tag, seq_name],
        ) {
            eprintln!("[FS] reference INSERT failed: {e}");
        }
    }
}

pub(super) fn insert_instance(conn: &Connection, rec: &InstanceRecord, mtime: i64) {
    let result = conn.execute(
        "INSERT OR REPLACE INTO instances VALUES \
         (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,\
          ?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36,?37)",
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
            &rec.attributes_json,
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
        eprintln!("[FS] INSERT failed for {}: {e}", rec.file_path);
    }
}
