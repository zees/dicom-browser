mod group;
mod query;
mod record;
mod refs;

use std::path::Path;
use std::time::UNIX_EPOCH;

use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;

use crate::backend::{
    is_rtdose, is_rtimage, is_rtplan, is_rtstruct, is_spatial_reg, is_structured_report,
};

use dicom_dictionary_std::tags;
use refs::{
    extract_common_instance_refs, extract_general_or_common_refs, extract_plan_overview_refs,
    extract_rtplan_image_refs, extract_rtstruct_image_refs, extract_sequence_refs,
    extract_spatial_reg_refs, extract_sr_content_refs,
};

pub(in crate::backend::filesystem) use group::{
    group_into_patients, instance_attributes_from_record,
};
pub(in crate::backend::filesystem) use query::record_matches_query;
pub(super) use record::{InstanceRecord, ParsedInstance, RefTuple};

// ---------------------------------------------------------------------------
// Filesystem helper
// ---------------------------------------------------------------------------

pub(super) fn file_mtime(path: &Path) -> Option<i64> {
    metadata_mtime(&std::fs::metadata(path).ok()?)
}

/// The mtime of a directory-walk entry. On Windows the metadata comes from the
/// directory listing itself, so a full scan does not open every file just to
/// stat it (plan-84 §1); elsewhere it is one `stat`, as before.
pub(super) fn entry_mtime(entry: &walkdir::DirEntry) -> Option<i64> {
    metadata_mtime(&entry.metadata().ok()?)
}

fn metadata_mtime(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

/// Current wall-clock time as unix seconds. Used to stamp/evict cached roots.
pub(super) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// DICOM element helpers
// ---------------------------------------------------------------------------

fn get_str(obj: &dicom_object::DefaultDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Top-level parse entry point
// ---------------------------------------------------------------------------

/// Open a DICOM file up to `stop_tag`, tolerating dumped-message encodings
/// (preamble-less file meta group, or a headerless data set) via the shared
/// lenient opener.
fn open_until(path: &Path, stop_tag: Tag) -> Option<dicom_object::DefaultDicomObject> {
    crate::dicomhelper::open::open_lenient_until(path, stop_tag).ok()
}

/// Parse a DICOM file and extract all indexable data.
/// Returns `None` if the file is not valid DICOM or is missing mandatory UIDs.
pub(super) fn parse_dicom_file(path: &Path, path_str: &str) -> Option<ParsedInstance> {
    // `read_until` excludes the stop tag itself.
    //
    // Default: stop just past ReferencedFrameOfReferenceSequence (3006,0010), the last
    // header-level sequence we need from RTSTRUCT files. This skips the heavy contour/ROI
    // sequences that start at (3006,0020) and make large RTSTRUCT files expensive to read.
    //
    // RT Plan only: read through TreatmentSite (3010,0077), the farthest field we index.
    // RT Plan files do not carry large contour payloads so the extra read depth is acceptable.
    //
    // RT Image: read through ReferencedStructureSetSequence (300C,0060), the farthest top-level
    // reference sequence it carries (RT Image also has ReferencedRTPlanSequence (300C,0002)).
    //
    // RT Dose: read through PlanOverviewSequence (300C,0116). Besides the top-level
    // ReferencedRTPlanSequence (300C,0002) and ReferencedStructureSetSequence (300C,0060), newer
    // composite doses nest a ReferencedStructureSetSequence inside PlanOverviewSequence; without
    // reaching it those references are silently dropped.
    //
    // All of these sit past the default stop tag but before the pixel data (7FE0,0010), so the
    // heavy payload is still skipped.
    const TAG_STOP_DEFAULT: Tag = Tag(0x3006, 0x0011); // just past (3006,0010)
    const TAG_STOP_RTPLAN: Tag = tags::TREATMENT_SITE_CODE_SEQUENCE; // just past TreatmentSite (3010,0077)
    const TAG_STOP_RTREF: Tag = crate::dicomhelper::stop_tags::AFTER_REFERENCED_STRUCTURE_SET;
    const TAG_STOP_RTDOSE: Tag = tags::PLAN_OVERVIEW_INDEX; // just past PlanOverviewSequence (300C,0116)

    // Read once to the default depth. Modality (0008,0060) sits far before TAG_STOP_DEFAULT,
    // so this single read already tells us the modality — and for every modality except
    // RT Plan / RT Dose / RT Image (which need deeper reference sequences), the default depth
    // is also the correct final depth. Crucially this keeps RTSTRUCT stopped before its heavy
    // contour/ROI sequences (3006,0020+). Only the three RT modalities that carry references
    // past the default stop pay for a second, deeper read below.
    let mut obj = open_until(path, TAG_STOP_DEFAULT)?;

    let modality = get_str(&obj, tags::MODALITY);
    let deeper_stop = if is_rtplan(&modality) {
        Some(TAG_STOP_RTPLAN)
    } else if is_rtdose(&modality) {
        Some(TAG_STOP_RTDOSE)
    } else if is_rtimage(&modality) {
        Some(TAG_STOP_RTREF)
    } else {
        None
    };
    if let Some(stop_tag) = deeper_stop {
        obj = open_until(path, stop_tag)?;
    }

    let record = InstanceRecord {
        file_path: path_str.to_owned(),
        patient_id: get_str(&obj, tags::PATIENT_ID),
        patient_name: get_str(&obj, tags::PATIENT_NAME),
        patient_birth_date: get_str(&obj, tags::PATIENT_BIRTH_DATE),
        patient_sex: get_str(&obj, tags::PATIENT_SEX),
        study_instance_uid: get_str(&obj, tags::STUDY_INSTANCE_UID),
        study_date: get_str(&obj, tags::STUDY_DATE),
        study_description: get_str(&obj, tags::STUDY_DESCRIPTION),
        accession_number: get_str(&obj, tags::ACCESSION_NUMBER),
        series_instance_uid: get_str(&obj, tags::SERIES_INSTANCE_UID),
        series_number: get_str(&obj, tags::SERIES_NUMBER),
        modality: get_str(&obj, tags::MODALITY),
        series_description: get_str(&obj, tags::SERIES_DESCRIPTION),
        sop_instance_uid: get_str(&obj, tags::SOP_INSTANCE_UID),
        sop_class_uid: get_str(&obj, tags::SOP_CLASS_UID),
        instance_number: get_str(&obj, tags::INSTANCE_NUMBER),
        structure_set_label: get_str(&obj, tags::STRUCTURE_SET_LABEL),
        structure_set_name: get_str(&obj, tags::STRUCTURE_SET_NAME),
        structure_set_date: get_str(&obj, tags::STRUCTURE_SET_DATE),
        structure_set_time: get_str(&obj, tags::STRUCTURE_SET_TIME),
        rt_plan_label: get_str(&obj, tags::RT_PLAN_LABEL),
        rt_plan_name: get_str(&obj, tags::RT_PLAN_NAME),
        rt_plan_description: get_str(&obj, tags::RT_PLAN_DESCRIPTION),
        rt_plan_date: get_str(&obj, tags::RT_PLAN_DATE),
        rt_plan_time: get_str(&obj, tags::RT_PLAN_TIME),
        plan_intent: get_str(&obj, tags::PLAN_INTENT),
        treatment_site: get_str(&obj, tags::TREATMENT_SITE),
        content_date: get_str(&obj, tags::CONTENT_DATE),
        content_time: get_str(&obj, tags::CONTENT_TIME),
        dose_type: get_str(&obj, tags::DOSE_TYPE),
        dose_comment: get_str(&obj, tags::DOSE_COMMENT),
        dose_summation_type: get_str(&obj, tags::DOSE_SUMMATION_TYPE),
        image_position_patient: get_str(&obj, tags::IMAGE_POSITION_PATIENT),
        rows: get_str(&obj, tags::ROWS),
        columns: get_str(&obj, tags::COLUMNS),
    };

    if record.study_instance_uid.is_empty()
        || record.series_instance_uid.is_empty()
        || record.sop_instance_uid.is_empty()
    {
        return None;
    }

    let mut references: Vec<(String, String, Vec<record::RefTuple>)> = Vec::new();

    if is_rtstruct(&record.modality) {
        references.push((
            "(3006,0016)".into(),
            "ContourImageSequence".into(),
            extract_rtstruct_image_refs(&obj),
        ));
    }
    if is_rtplan(&record.modality) {
        references.push((
            "(300C,0060)".into(),
            "ReferencedStructureSetSequence".into(),
            extract_sequence_refs(&obj, tags::REFERENCED_STRUCTURE_SET_SEQUENCE),
        ));
        references.push((
            "(300A,00CA)".into(),
            "PlannedVerificationImageSequence".into(),
            extract_rtplan_image_refs(&obj, tags::PLANNED_VERIFICATION_IMAGE_SEQUENCE),
        ));
        references.push((
            "(300C,0042)".into(),
            "ReferencedReferenceImageSequence".into(),
            extract_rtplan_image_refs(&obj, tags::REFERENCED_REFERENCE_IMAGE_SEQUENCE),
        ));
    }
    if is_rtdose(&record.modality) {
        references.push((
            "(300C,0002)".into(),
            "ReferencedRTPlanSequence".into(),
            extract_sequence_refs(&obj, tags::REFERENCED_RT_PLAN_SEQUENCE),
        ));
        references.push((
            "(300C,0060)".into(),
            "ReferencedStructureSetSequence".into(),
            extract_sequence_refs(&obj, tags::REFERENCED_STRUCTURE_SET_SEQUENCE),
        ));
        references.push((
            "(0008,1140)".into(),
            "ReferencedImageSequence".into(),
            extract_common_instance_refs(&obj),
        ));
        references.push((
            "(300C,0116)".into(),
            "PlanOverviewSequence".into(),
            extract_plan_overview_refs(&obj),
        ));
    }
    if is_rtimage(&record.modality) {
        references.push((
            "(300C,0002)".into(),
            "ReferencedRTPlanSequence".into(),
            extract_sequence_refs(&obj, tags::REFERENCED_RT_PLAN_SEQUENCE),
        ));
    }
    if is_spatial_reg(&record.modality) {
        references.push((
            "(0008,1140)".into(),
            "ReferencedImageSequence".into(),
            extract_spatial_reg_refs(&obj),
        ));
    }
    if is_structured_report(&record.modality) {
        references.push((
            "(0040,A730)".into(),
            "ContentSequence".into(),
            extract_sr_content_refs(&obj),
        ));
    }
    let is_known = is_rtstruct(&record.modality)
        || is_rtplan(&record.modality)
        || is_rtdose(&record.modality)
        || is_rtimage(&record.modality)
        || is_spatial_reg(&record.modality)
        || is_structured_report(&record.modality);
    if !is_known {
        let refs = extract_general_or_common_refs(&obj);
        if !refs.is_empty() {
            references.push(("(0008,1140)".into(), "ReferencedImageSequence".into(), refs));
        }
    }

    Some(ParsedInstance { record, references })
}
