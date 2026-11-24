// ---------------------------------------------------------------------------
// DICOM tag constants (identifiers)
// ---------------------------------------------------------------------------

// RT Structure Set
// RT Plan
// RT Dose
// Images

// ---------------------------------------------------------------------------
// Internal record (maps 1:1 to a DB row)
// ---------------------------------------------------------------------------

/// Reachable from anywhere under `backend::filesystem`: `db::common::instance_from_row`
/// maps DB rows into it, `db::*` read/write helpers pass it around, and the
/// `filesystem`-level files (`scan.rs`, `backend_impl.rs`, `delete_impl.rs`) construct
/// or consume it directly.
#[derive(Debug, Clone)]
pub(in crate::backend::filesystem) struct InstanceRecord {
    pub file_path: String,
    pub patient_id: String,
    pub patient_name: String,
    pub patient_birth_date: String,
    pub patient_sex: String,
    pub study_instance_uid: String,
    pub study_date: String,
    pub study_description: String,
    pub accession_number: String,
    pub series_instance_uid: String,
    pub series_number: String,
    pub modality: String,
    pub series_description: String,
    pub sop_instance_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
    // RT Structure Set
    pub structure_set_label: String,
    pub structure_set_name: String,
    pub structure_set_date: String,
    pub structure_set_time: String,
    // RT Plan
    pub rt_plan_label: String,
    pub rt_plan_name: String,
    pub rt_plan_description: String,
    pub rt_plan_date: String,
    pub rt_plan_time: String,
    pub plan_intent: String,
    pub treatment_site: String,
    // RT Dose
    pub content_date: String,
    pub content_time: String,
    pub dose_type: String,
    pub dose_comment: String,
    pub dose_summation_type: String,
    // Images
    pub image_position_patient: String,
    pub rows: String,
    pub columns: String,
}

/// Tuple returned by all reference extractors:
/// `(to_sop_instance_uid, to_sop_class_uid, to_study_instance_uid, to_series_instance_uid)`.
/// Study/series fields are empty when the source sequence does not carry that context.
/// Reachable from `db::write::store_references`, outside the `parser` module.
pub(in crate::backend::filesystem) type RefTuple = (String, String, String, String);

/// Output of a successful DICOM file parse. Reachable from `scan.rs`, outside the
/// `parser` module.
pub(in crate::backend::filesystem) struct ParsedInstance {
    pub record: InstanceRecord,
    /// Each entry is `(sequence_tag_str, sequence_name_str, refs)` to be persisted.
    pub references: Vec<(String, String, Vec<RefTuple>)>,
}
