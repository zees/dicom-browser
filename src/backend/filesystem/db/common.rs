use crate::backend::filesystem::parser::InstanceRecord;

// ---------------------------------------------------------------------------
// Shared spine: column list, row mapper, root-scope SQL/params
// ---------------------------------------------------------------------------

/// The `instances` columns, in the exact order [`instance_from_row`] reads them.
/// Shared by every `SELECT` that maps rows via `instance_from_row` so the column
/// order can never drift out of sync with the row reader. Only used within `db::`
/// (by `read.rs`), so `pub(super)` (visible to `db` and its descendants) is enough.
pub(super) const INSTANCE_COLUMNS: &str = "file_path, patient_id, patient_name, \
    patient_birth_date, patient_sex, study_instance_uid, study_date, study_description, \
    accession_number, series_instance_uid, series_number, modality, series_description, \
    sop_instance_uid, sop_class_uid, instance_number, structure_set_label, structure_set_name, \
    structure_set_date, structure_set_time, rt_plan_label, rt_plan_name, rt_plan_description, \
    rt_plan_date, rt_plan_time, plan_intent, treatment_site, content_date, content_time, \
    dose_type, dose_comment, dose_summation_type, image_position_patient, rows, columns";

/// `SELECT` body for outgoing references of a single SOP instance. Includes an
/// `available` flag (`EXISTS` in `instances`). Bind `?1` to the from-SOP UID and
/// `?2`/`?3` to the active-root scope pair (see [`root_scope_params`]): the
/// endpoint JOIN is restricted to the browsed root so `available`/`modality`
/// reflect that location, not any other root in the shared cache DB.
/// Reachable from `references.rs` and `delete_impl.rs`, outside the `db` module.
pub(in crate::backend::filesystem) const REFERENCES_FROM_SQL: &str = "SELECT r.from_sop_instance_uid, \
    r.to_sop_instance_uid, r.to_sop_class_uid, r.to_study_instance_uid, r.to_series_instance_uid, \
    r.sequence_tag, r.sequence_name, \
    (i.sop_instance_uid IS NOT NULL), COALESCE(i.modality, '') \
    FROM instance_references r \
    LEFT JOIN instances i ON i.sop_instance_uid = r.to_sop_instance_uid \
        AND (i.file_path = ?2 OR i.file_path LIKE ?3) \
    WHERE r.from_sop_instance_uid = ?1";

/// `ORDER BY` body that decides which row stands for a SOP instance stored more
/// than once under one root: the newest file, the path breaking ties (mtime is
/// whole seconds). Every query that collapses such copies orders by this, so
/// showing an instance in the tree, opening it and loading its series all pick
/// the same file — after an edited copy was saved next to its original, the
/// copy (plan-55 G4).
/// Reachable from `backend_impl.rs` (`query_instances`), outside the `db` module.
pub(in crate::backend::filesystem) const NEWEST_COPY_FIRST: &str = "file_mtime DESC, file_path ASC";

/// Only used within `db::` (by `read.rs`), so `pub(super)`.
pub(super) fn instance_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InstanceRecord> {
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

/// Only used within `db::` (by `read.rs` and `maintenance.rs`), so `pub(super)`.
pub(super) fn root_scope_sql() -> &'static str {
    "(file_path = ?1 OR file_path LIKE ?2)"
}

/// Build the `(exact, like_prefix)` parameter pair used to scope a query to the
/// root path itself plus everything beneath it. Pairs with [`root_scope_sql`].
/// Reachable from `backend_impl.rs` (`query_instances`), outside the `db` module,
/// in addition to nearly every read/write/maintenance helper within `db::`.
pub(in crate::backend::filesystem) fn root_scope_params(root_path_str: &str) -> (String, String) {
    let root_with_sep = format!(
        "{}{}",
        root_path_str.trim_end_matches(['\\', '/']),
        std::path::MAIN_SEPARATOR
    );
    (root_path_str.to_owned(), format!("{root_with_sep}%"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::filesystem::db::read::load_all_for_root;
    use crate::backend::filesystem::db::write::insert_instance;
    use rusqlite::Connection;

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
    fn insert_then_load_roundtrips_all_columns() {
        // Guards the column mapping after `attributes_json` was removed: every
        // field must survive insert → load unshifted. Each field carries a
        // distinct value so an off-by-one in `instance_from_row` is visible.
        // Paths use the native separator: `root_scope_params` builds its LIKE
        // prefix with `MAIN_SEPARATOR`, so a hardcoded `/` fails on Windows.
        let sep = std::path::MAIN_SEPARATOR;
        let conn = mem_db_full_schema();
        let rec = InstanceRecord {
            file_path: format!("{sep}root{sep}img.dcm"),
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

        let loaded = load_all_for_root(&conn, &format!("{sep}root")).unwrap();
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
}
