use log::error;
use rusqlite::{Connection, params};

use crate::backend::filesystem::parser::{InstanceRecord, RefTuple};

// ---------------------------------------------------------------------------
// Write
// ---------------------------------------------------------------------------

/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn store_references(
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

/// Reachable from `scan.rs` (`scan_and_sync`), outside the `db` module.
pub(in crate::backend::filesystem) fn insert_instance(
    conn: &Connection,
    rec: &InstanceRecord,
    mtime: i64,
) {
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
