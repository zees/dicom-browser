use dicom_core::Tag;

// ---------------------------------------------------------------------------
// DICOM tag constants (identifiers)
// ---------------------------------------------------------------------------

pub(super) const TAG_PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
pub(super) const TAG_PATIENT_ID: Tag = Tag(0x0010, 0x0020);
pub(super) const TAG_PATIENT_BIRTH_DATE: Tag = Tag(0x0010, 0x0030);
pub(super) const TAG_PATIENT_SEX: Tag = Tag(0x0010, 0x0040);
pub(super) const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
pub(super) const TAG_STUDY_DATE: Tag = Tag(0x0008, 0x0020);
pub(super) const TAG_STUDY_DESCRIPTION: Tag = Tag(0x0008, 0x1030);
pub(super) const TAG_ACCESSION_NUMBER: Tag = Tag(0x0008, 0x0050);
pub(super) const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
pub(super) const TAG_SERIES_NUMBER: Tag = Tag(0x0020, 0x0011);
pub(super) const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
pub(super) const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
pub(super) const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
pub(super) const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
pub(super) const TAG_INSTANCE_NUMBER: Tag = Tag(0x0020, 0x0013);
// RT Structure Set
pub(super) const TAG_STRUCTURE_SET_LABEL: Tag = Tag(0x3006, 0x0002);
pub(super) const TAG_STRUCTURE_SET_NAME: Tag = Tag(0x3006, 0x0004);
pub(super) const TAG_STRUCTURE_SET_DATE: Tag = Tag(0x3006, 0x0008);
pub(super) const TAG_STRUCTURE_SET_TIME: Tag = Tag(0x3006, 0x0009);
// RT Plan
pub(super) const TAG_RT_PLAN_LABEL: Tag = Tag(0x300A, 0x0002);
pub(super) const TAG_RT_PLAN_NAME: Tag = Tag(0x300A, 0x0003);
pub(super) const TAG_RT_PLAN_DESCRIPTION: Tag = Tag(0x300A, 0x0004);
pub(super) const TAG_RT_PLAN_DATE: Tag = Tag(0x300A, 0x0006);
pub(super) const TAG_RT_PLAN_TIME: Tag = Tag(0x300A, 0x0007);
pub(super) const TAG_PLAN_INTENT: Tag = Tag(0x300A, 0x000A);
pub(super) const TAG_TREATMENT_SITE: Tag = Tag(0x3010, 0x0077);
// RT Dose
pub(super) const TAG_CONTENT_DATE: Tag = Tag(0x0008, 0x0023);
pub(super) const TAG_CONTENT_TIME: Tag = Tag(0x0008, 0x0033);
pub(super) const TAG_DOSE_TYPE: Tag = Tag(0x3004, 0x0004);
pub(super) const TAG_DOSE_COMMENT: Tag = Tag(0x3004, 0x0006);
pub(super) const TAG_DOSE_SUMMATION_TYPE: Tag = Tag(0x3004, 0x000A);
// Images
pub(super) const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
pub(super) const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
pub(super) const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);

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
