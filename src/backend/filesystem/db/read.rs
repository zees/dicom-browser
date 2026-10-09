use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};

use crate::backend::BackendError;
use crate::backend::filesystem::parser::InstanceRecord;
use crate::backend::references::InstanceReference;

use super::common::{
    INSTANCE_COLUMNS, NEWEST_COPY_FIRST, instance_from_row, root_scope_params, root_scope_sql,
};

// ---------------------------------------------------------------------------
// Read
// ---------------------------------------------------------------------------

/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn load_file_mtimes_for_root(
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
/// When the root holds the instance more than once, a copy in `prefer`
/// (`(study_uid, series_uid)`, the node the caller is looking at) wins, then
/// [`NEWEST_COPY_FIRST`] — the same choice `query_instances` and
/// [`paths_for_series_in_root`] make, so the file opened is the file the tree
/// describes (plan-55 G4).
///
/// Reachable from `backend_impl.rs` (`get_instance`) and `delete_impl.rs`
/// (`delete_instances`), outside the `db` module.
pub(in crate::backend::filesystem) fn file_path_for_sop_in_root(
    conn: &Connection,
    sop_instance_uid: &str,
    root_path_str: &str,
    prefer: Option<(&str, &str)>,
) -> Result<Option<String>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let (study, series) = prefer.unwrap_or(("", ""));
    conn.query_row(
        &format!(
            "SELECT file_path FROM instances \
             WHERE sop_instance_uid = ?1 AND (file_path = ?2 OR file_path LIKE ?3) \
             ORDER BY (study_instance_uid = ?4 AND series_instance_uid = ?5) DESC, \
                      {NEWEST_COPY_FIRST} \
             LIMIT 1"
        ),
        params![sop_instance_uid, root_exact, root_prefix, study, series],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| BackendError(format!("DB query failed: {e}")))
}

/// Resolve `(sop_instance_uid, file_path)` for every instance in a series,
/// scoped to the active root. Lets the filesystem backend read a whole series
/// in a single DB round-trip instead of one path lookup per instance.
/// Reachable from `backend_impl.rs` (`get_series_objects`, `local_series_paths`),
/// outside the `db` module.
///
/// The `instances` table is keyed by `file_path`, so a dataset that stores the
/// same SOP instance twice under one root (e.g. an original tree plus a flat
/// `Export/` copy) has one row per copy. Returning both would hand the caller
/// the same slice twice — for `get_series_objects` that means a volume with
/// double the slices at unchanged spacing, i.e. an image stretched along the
/// slice axis. One row per `sop_instance_uid` survives, chosen by
/// [`NEWEST_COPY_FIRST`] — deterministic, and the same copy `query_instances`
/// shows and `get_instance` opens.
pub(in crate::backend::filesystem) fn paths_for_series_in_root(
    conn: &Connection,
    study_instance_uid: &str,
    series_instance_uid: &str,
    root_path_str: &str,
) -> Result<Vec<(String, String)>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT sop_instance_uid, file_path FROM ( \
                SELECT sop_instance_uid, file_path, ROW_NUMBER() OVER ( \
                    PARTITION BY sop_instance_uid ORDER BY {NEWEST_COPY_FIRST}) AS copy_rank \
                FROM instances \
                WHERE study_instance_uid = ?1 AND series_instance_uid = ?2 \
                  AND (file_path = ?3 OR file_path LIKE ?4) \
             ) WHERE copy_rank = 1"
        ))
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

/// One Series summary row as read by [`series_for_study_in_root`]:
/// `(series_uid, series_number, modality, series_description, content_date, content_time)`.
pub(in crate::backend::filesystem) type SeriesSummaryRow =
    (String, String, String, String, String, String);

/// Resolve the Series of a study, scoped to the active root. Returns one row per
/// distinct `series_instance_uid` (see [`SeriesSummaryRow`]). The cache DB is
/// shared across every folder ever opened, so the same study UID can appear under
/// multiple roots; scoping to `file_path` ensures the tree shows only the Series
/// physically present under the folder the user is browsing.
/// Reachable from `backend_impl.rs` (`query_series`), outside the `db` module.
pub(in crate::backend::filesystem) fn series_for_study_in_root(
    conn: &Connection,
    study_instance_uid: &str,
    root_path_str: &str,
) -> Result<Vec<SeriesSummaryRow>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn
        .prepare(
            "SELECT series_instance_uid, series_number, modality, series_description, \
                    MIN(content_date), MIN(content_time) \
             FROM instances \
             WHERE study_instance_uid = ?1 AND (file_path = ?2 OR file_path LIKE ?3) \
             GROUP BY series_instance_uid",
        )
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let rows = stmt
        .query_map(
            params![study_instance_uid, root_exact, root_prefix],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4).unwrap_or_default(),
                    row.get::<_, String>(5).unwrap_or_default(),
                ))
            },
        )
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn load_all_for_root(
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
/// Reachable from `delete_impl.rs` (`collect_reference_closure`), outside the
/// `db` module.
pub(in crate::backend::filesystem) fn record_for_sop_in_root(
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
/// Reachable from `delete_impl.rs` (`collect_reference_closure`), outside the
/// `db` module.
pub(in crate::backend::filesystem) fn referrers_in_root(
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
/// Reachable from `delete_impl.rs` (`collect_scope`), outside the `db` module.
pub(in crate::backend::filesystem) fn records_for_scope(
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

/// Reachable from `references.rs` (`references_from`, `references_to`) and
/// `delete_impl.rs` (`collect_reference_closure`), outside the `db` module.
pub(in crate::backend::filesystem) fn query_references(
    conn: &Connection,
    sql: &str,
    uid: &str,
    // Active root, scoping the `instances` JOIN so the endpoint's `available`
    // flag / derived study/series/modality reflect the folder being browsed
    // rather than any other root in the shared cache DB. Bound as `?2`/`?3`.
    root_path_str: &str,
    // Whether an empty endpoint modality may be derived from `to_sop_class_uid`.
    // Only valid for outgoing references, where that class UID describes the
    // endpoint; for incoming references it describes the queried instance itself.
    derive_modality_fallback: bool,
) -> Result<Vec<InstanceReference>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn.prepare(sql).map_err(|e| BackendError(e.to_string()))?;
    let refs = stmt
        .query_map(params![uid, root_exact, root_prefix], |row| {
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

/// Distinct indexed file paths of one patient, scoped to the active root
/// (plan-47 §4.6). The caller turns these into the directories to reconcile.
/// Reachable from `scan.rs` (`patient_paths`), outside the `db` module.
pub(in crate::backend::filesystem) fn file_paths_for_patient_in_root(
    conn: &Connection,
    patient_id: &str,
    root_path_str: &str,
) -> Result<Vec<String>, BackendError> {
    let (root_exact, root_prefix) = root_scope_params(root_path_str);
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT file_path FROM instances \
             WHERE patient_id = ?1 AND (file_path = ?2 OR file_path LIKE ?3)",
        )
        .map_err(|e| BackendError(format!("DB prepare failed: {e}")))?;
    let rows = stmt
        .query_map(params![patient_id, root_exact, root_prefix], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|e| BackendError(format!("DB query failed: {e}")))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::filesystem::db::write::insert_instance;

    fn mem_db_with_rows(rows: &[(&str, &str)]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE instances (file_path TEXT PRIMARY KEY, sop_instance_uid TEXT NOT NULL,
                file_mtime INTEGER NOT NULL DEFAULT 0,
                study_instance_uid TEXT NOT NULL DEFAULT '',
                series_instance_uid TEXT NOT NULL DEFAULT '');",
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
        let resolved = file_path_for_sop_in_root(&conn, "1.2.3", &root_b, None).unwrap();
        assert_eq!(resolved.as_deref(), Some(new_path.as_str()));
    }

    #[test]
    fn duplicate_sop_resolves_to_the_newest_copy_everywhere() {
        // An edited copy saved next to its original, keeping the SOP UID
        // (plan-55 G4). The copy's path sorts *first*, so a path-based pick
        // would choose the original; the newer file must win in all three
        // lookups — opening, loading the series, and the tree listing.
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_full_schema();
        let root = format!("{sep}data{sep}R");
        let original = format!("{root}{sep}z_original.dcm");
        let copy = format!("{root}{sep}a_copy.dcm");
        insert_instance(&conn, &rec(&original, "p", "st", "se", "s1"), 100);
        insert_instance(&conn, &rec(&copy, "p", "st", "se", "s1"), 200);

        let opened = file_path_for_sop_in_root(&conn, "s1", &root, None).unwrap();
        assert_eq!(opened.as_deref(), Some(copy.as_str()));
        let series = paths_for_series_in_root(&conn, "st", "se", &root).unwrap();
        assert_eq!(series, vec![("s1".to_owned(), copy.clone())]);

        // The original touched later wins again: "newest" is the file's mtime.
        insert_instance(&conn, &rec(&original, "p", "st", "se", "s1"), 300);
        let opened = file_path_for_sop_in_root(&conn, "s1", &root, None).unwrap();
        assert_eq!(opened.as_deref(), Some(original.as_str()));
    }

    #[test]
    fn duplicate_sop_prefers_the_copy_in_the_requested_series() {
        // A copy whose SeriesInstanceUID was edited but not its SOP UID shows
        // up under the new series; opening it from the *old* series node must
        // still open the file that node describes, even though it is older.
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_full_schema();
        let root = format!("{sep}data{sep}R");
        let original = format!("{root}{sep}original.dcm");
        let moved = format!("{root}{sep}moved.dcm");
        insert_instance(&conn, &rec(&original, "p", "st", "se_old", "s1"), 100);
        insert_instance(&conn, &rec(&moved, "p", "st", "se_new", "s1"), 200);

        let from_old = file_path_for_sop_in_root(&conn, "s1", &root, Some(("st", "se_old")));
        assert_eq!(from_old.unwrap().as_deref(), Some(original.as_str()));
        let from_new = file_path_for_sop_in_root(&conn, "s1", &root, Some(("st", "se_new")));
        assert_eq!(from_new.unwrap().as_deref(), Some(moved.as_str()));
    }

    #[test]
    fn file_path_for_sop_missing_in_root_is_none() {
        // The only cached row lives under a different root: the active root has
        // no such instance, so the lookup must yield None (not the stale path).
        let sep = std::path::MAIN_SEPARATOR;
        let old_path = format!("{sep}data{sep}A{sep}img.dcm");
        let conn = mem_db_with_rows(&[(old_path.as_str(), "1.2.3")]);

        let root_b = format!("{sep}data{sep}B");
        let resolved = file_path_for_sop_in_root(&conn, "1.2.3", &root_b, None).unwrap();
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
        let resolved = file_path_for_sop_in_root(&conn, "1.2.3", &root_b, None).unwrap();
        assert_eq!(resolved, None);
    }

    /// Build an in-memory DB with the columns eviction/referrer lookups touch.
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

    /// Full `instances` schema (post-migration, i.e. without `attributes_json`).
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
    fn series_for_study_is_root_scoped() {
        // Same study UID cached under two roots (the dataset was copied to a
        // subset folder). Querying under root R must return only the two series
        // whose files live under R, never the extra series indexed under Other.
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
            &rec(&format!("{root}{sep}b.dcm"), "p", "st", "se2", "s2"),
            1,
        );
        // Same study, but this series only exists under the other root — it must
        // not leak into the tree when browsing R.
        insert_instance(
            &conn,
            &rec(&format!("{other}{sep}c.dcm"), "p", "st", "se3", "s3"),
            1,
        );

        let mut series: Vec<String> = series_for_study_in_root(&conn, "st", &root)
            .unwrap()
            .into_iter()
            .map(|(uid, ..)| uid)
            .collect();
        series.sort();
        assert_eq!(series, vec!["se1".to_owned(), "se2".to_owned()]);
    }

    #[test]
    fn paths_for_series_returns_one_path_per_sop() {
        // Two copies of the same series under one root (an original tree plus a
        // flat export). Each SOP must be resolved exactly once: returning both
        // copies would build a volume with twice the slices at unchanged
        // spacing, stretching the image along the slice axis.
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_full_schema();
        let root = format!("{sep}data{sep}R");
        let tree = format!("{root}{sep}study{sep}series");
        let export = format!("{root}{sep}Export");
        for (dir, name) in [
            (&tree, "1"),
            (&tree, "2"),
            (&export, "CT-1"),
            (&export, "CT-2"),
        ] {
            let sop = if name.ends_with('1') { "s1" } else { "s2" };
            insert_instance(
                &conn,
                &rec(&format!("{dir}{sep}{name}.dcm"), "p", "st", "se", sop),
                1,
            );
        }

        let mut resolved = paths_for_series_in_root(&conn, "st", "se", &root).unwrap();
        resolved.sort();
        let sops: Vec<&str> = resolved.iter().map(|(sop, _)| sop.as_str()).collect();
        assert_eq!(sops, vec!["s1", "s2"], "one row per SOP instance");
        // Deterministic pick: equal mtimes, so the lexicographically smallest
        // path of each group.
        assert_eq!(
            resolved.iter().map(|(_, p)| p.as_str()).collect::<Vec<_>>(),
            vec![
                format!("{export}{sep}CT-1.dcm").as_str(),
                format!("{export}{sep}CT-2.dcm").as_str()
            ]
        );
    }

    #[test]
    fn paths_for_series_is_root_scoped() {
        // A copy of the same series under a different root must not be picked up.
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_full_schema();
        let root = format!("{sep}data{sep}R");
        let other = format!("{sep}data{sep}Other");
        insert_instance(
            &conn,
            &rec(&format!("{root}{sep}a.dcm"), "p", "st", "se", "s1"),
            1,
        );
        insert_instance(
            &conn,
            &rec(&format!("{other}{sep}b.dcm"), "p", "st", "se", "s2"),
            1,
        );

        let resolved = paths_for_series_in_root(&conn, "st", "se", &root).unwrap();
        assert_eq!(
            resolved,
            vec![("s1".to_owned(), format!("{root}{sep}a.dcm"))]
        );
    }
}
