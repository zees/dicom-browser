use std::collections::HashMap;
use std::path::Path;
use std::time::UNIX_EPOCH;

use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;
use dicom_object::{OpenFileOptions, file::ReadPreamble};

use crate::backend::{
    DicomAttribute, Instance, LoadState, Patient, Series, Study, StudyQuery, is_image_modality,
    is_rtdose, is_rtimage, is_rtplan, is_rtstruct, is_spatial_reg, is_structured_report,
};

// ---------------------------------------------------------------------------
// DICOM tag constants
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
// Reference sequences (RT chain)
const TAG_REF_STRUCTURE_SET_SEQ: Tag = Tag(0x300C, 0x0060); // RTPLAN → RTSTRUCT
const TAG_REF_RT_PLAN_SEQ: Tag = Tag(0x300C, 0x0002); // RTDOSE → RTPLAN
const TAG_PLAN_OVERVIEW_SEQ: Tag = Tag(0x300C, 0x0116); // RTDOSE Plan Overview Sequence (may nest a struct-set ref)
const TAG_REF_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REF_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
// RTSTRUCT → image references (nested 4 levels deep)
const TAG_REF_FRAME_OF_REF_SEQ: Tag = Tag(0x3006, 0x0010); // ReferencedFrameOfReferenceSequence
const TAG_RT_REF_STUDY_SEQ: Tag = Tag(0x3006, 0x0012); // RTReferencedStudySequence
const TAG_RT_REF_SERIES_SEQ: Tag = Tag(0x3006, 0x0014); // RTReferencedSeriesSequence
const TAG_CONTOUR_IMAGE_SEQ: Tag = Tag(0x3006, 0x0016); // ContourImageSequence
// Generic image reference sequence
const TAG_REF_IMAGE_SEQ: Tag = Tag(0x0008, 0x1140); // ReferencedImageSequence
// General Reference Module
const TAG_SOURCE_IMAGE_SEQ: Tag = Tag(0x0008, 0x2112); // SourceImageSequence
// Spatial Registration
const TAG_REGISTRATION_SEQ: Tag = Tag(0x0070, 0x0308); // RegistrationSequence
// Common Instance Reference Module
const TAG_STUDIES_OTHER_REF_SEQ: Tag = Tag(0x0008, 0x1200); // StudiesContainingOtherReferencedInstancesSequence
const TAG_REF_SERIES_SEQ: Tag = Tag(0x0008, 0x1115); // ReferencedSeriesSequence
const TAG_REF_INSTANCE_SEQ: Tag = Tag(0x0008, 0x114A); // ReferencedInstanceSequence
const TAG_STUDY_INSTANCE_UID_TAG: Tag = Tag(0x0020, 0x000D); // StudyInstanceUID (within sequence items)
const TAG_SERIES_INSTANCE_UID_TAG: Tag = Tag(0x0020, 0x000E); // SeriesInstanceUID (within sequence items)
// RTPLAN → RTIMAGE references (nested inside BeamSequence)
const TAG_BEAM_SEQ: Tag = Tag(0x300A, 0x00B0); // BeamSequence
const TAG_PLANNED_VERIF_IMAGE_SEQ: Tag = Tag(0x300A, 0x00CA); // PlannedVerificationImageSequence
const TAG_REF_REF_IMAGE_SEQ: Tag = Tag(0x300C, 0x0042); // ReferencedReferenceImageSequence
// Structured Report (SR/KO) content tree
const TAG_CONTENT_SEQ: Tag = Tag(0x0040, 0xA730); // ContentSequence (recursive)
const TAG_REF_SOP_SEQ: Tag = Tag(0x0008, 0x1199); // ReferencedSOPSequence (within a content item)

// ---------------------------------------------------------------------------
// Internal record (maps 1:1 to a DB row)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct InstanceRecord {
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
pub(super) type RefTuple = (String, String, String, String);

/// Output of a successful DICOM file parse.
pub(super) struct ParsedInstance {
    pub record: InstanceRecord,
    /// Each entry is `(sequence_tag_str, sequence_name_str, refs)` to be persisted.
    pub references: Vec<(String, String, Vec<RefTuple>)>,
}

// ---------------------------------------------------------------------------
// Filesystem helper
// ---------------------------------------------------------------------------

pub(super) fn file_mtime(path: &Path) -> Option<i64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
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
// Reference extractors
// ---------------------------------------------------------------------------

/// Extract all reference tuples from a flat top-level DICOM sequence.
/// Study and series UIDs are left empty (not available in these sequences).
fn extract_sequence_refs(obj: &dicom_object::DefaultDicomObject, seq_tag: Tag) -> Vec<RefTuple> {
    let Ok(elem) = obj.element(seq_tag) else {
        return Vec::new();
    };
    let DicomValue::Sequence(seq) = elem.value() else {
        return Vec::new();
    };
    seq.items()
        .iter()
        .filter_map(|item| {
            let sop_uid = item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            let class_uid = item
                .element(TAG_REF_SOP_CLASS_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            if sop_uid.is_empty() {
                None
            } else {
                Some((sop_uid, class_uid, String::new(), String::new()))
            }
        })
        .collect()
}

/// Extract references from the Common Instance Reference Module.
///
/// Tries `StudiesContainingOtherReferencedInstancesSequence (0008,1200)` first
/// (provides study + series + instance context), then falls back to
/// `ReferencedSeriesSequence (0008,1115)` (provides series + instance, no study),
/// then to `ReferencedImageSequence (0008,1140)` (instance only).
fn extract_common_instance_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    fn prim_str(item: &dicom_object::mem::InMemDicomObject, tag: Tag) -> String {
        item.element(tag)
            .ok()
            .and_then(|e| match e.value() {
                DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                _ => None,
            })
            .unwrap_or_default()
    }

    // 1. StudiesContainingOtherReferencedInstancesSequence (0008,1200)
    if let Ok(studies_elem) = obj.element(TAG_STUDIES_OTHER_REF_SEQ)
        && let DicomValue::Sequence(studies_seq) = studies_elem.value()
    {
        for study_item in studies_seq.items() {
            let study_uid = prim_str(study_item, TAG_STUDY_INSTANCE_UID_TAG);
            if let Ok(series_elem) = study_item.element(TAG_REF_SERIES_SEQ)
                && let DicomValue::Sequence(series_seq) = series_elem.value()
            {
                for series_item in series_seq.items() {
                    let series_uid = prim_str(series_item, TAG_SERIES_INSTANCE_UID_TAG);
                    if let Ok(inst_elem) = series_item.element(TAG_REF_INSTANCE_SEQ)
                        && let DicomValue::Sequence(inst_seq) = inst_elem.value()
                    {
                        for inst_item in inst_seq.items() {
                            let sop_uid = prim_str(inst_item, TAG_REF_SOP_INSTANCE_UID);
                            if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                                continue;
                            }
                            let class_uid = prim_str(inst_item, TAG_REF_SOP_CLASS_UID);
                            result.push((
                                sop_uid,
                                class_uid,
                                study_uid.clone(),
                                series_uid.clone(),
                            ));
                        }
                    }
                }
            }
        }
    }
    if !result.is_empty() {
        return result;
    }

    // 2. ReferencedSeriesSequence (0008,1115) at top level — no study UID available
    if let Ok(series_elem) = obj.element(TAG_REF_SERIES_SEQ)
        && let DicomValue::Sequence(series_seq) = series_elem.value()
    {
        for series_item in series_seq.items() {
            let series_uid = prim_str(series_item, TAG_SERIES_INSTANCE_UID_TAG);
            if let Ok(inst_elem) = series_item.element(TAG_REF_INSTANCE_SEQ)
                && let DicomValue::Sequence(inst_seq) = inst_elem.value()
            {
                for inst_item in inst_seq.items() {
                    let sop_uid = prim_str(inst_item, TAG_REF_SOP_INSTANCE_UID);
                    if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                        continue;
                    }
                    let class_uid = prim_str(inst_item, TAG_REF_SOP_CLASS_UID);
                    result.push((sop_uid, class_uid, String::new(), series_uid.clone()));
                }
            }
        }
    }
    if !result.is_empty() {
        return result;
    }

    // 3. ReferencedImageSequence (0008,1140) — instance only, no study/series
    extract_sequence_refs(obj, TAG_REF_IMAGE_SEQ)
}

/// Extract image references from an RTSTRUCT via the 4-level nested path:
/// ReferencedFrameOfReferenceSequence → RTReferencedStudySequence
///   → RTReferencedSeriesSequence → ContourImageSequence
fn extract_rtstruct_image_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    let Ok(fof_elem) = obj.element(TAG_REF_FRAME_OF_REF_SEQ) else {
        return result;
    };
    let DicomValue::Sequence(fof_seq) = fof_elem.value() else {
        return result;
    };

    for fof_item in fof_seq.items() {
        let Ok(study_elem) = fof_item.element(TAG_RT_REF_STUDY_SEQ) else {
            continue;
        };
        let DicomValue::Sequence(study_seq) = study_elem.value() else {
            continue;
        };

        for study_item in study_seq.items() {
            // In RTReferencedStudySequence, ReferencedSOPInstanceUID holds the Study Instance UID.
            let study_uid = study_item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();

            let Ok(series_elem) = study_item.element(TAG_RT_REF_SERIES_SEQ) else {
                continue;
            };
            let DicomValue::Sequence(series_seq) = series_elem.value() else {
                continue;
            };

            for series_item in series_seq.items() {
                let series_uid = series_item
                    .element(TAG_SERIES_INSTANCE_UID_TAG)
                    .ok()
                    .and_then(|e| match e.value() {
                        DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                        _ => None,
                    })
                    .unwrap_or_default();

                let Ok(img_elem) = series_item.element(TAG_CONTOUR_IMAGE_SEQ) else {
                    continue;
                };
                let DicomValue::Sequence(img_seq) = img_elem.value() else {
                    continue;
                };

                for img_item in img_seq.items() {
                    let sop_uid = img_item
                        .element(TAG_REF_SOP_INSTANCE_UID)
                        .ok()
                        .and_then(|e| match e.value() {
                            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                        continue;
                    }
                    let class_uid = img_item
                        .element(TAG_REF_SOP_CLASS_UID)
                        .ok()
                        .and_then(|e| match e.value() {
                            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    result.push((sop_uid, class_uid, study_uid.clone(), series_uid.clone()));
                }
            }
        }
    }
    result
}

/// Extract references nested inside an RT Dose's Plan Overview Sequence (300C,0116).
///
/// Each Plan Overview item may carry a Referenced Structure Set Sequence (300C,0060)
/// and/or a Referenced Image Sequence (0008,1140), each holding Referenced SOP
/// Class/Instance UID pairs. Newer composite doses place the structure-set link here
/// instead of (or in addition to) the top-level Referenced Structure Set Sequence.
/// Study/series UIDs are not carried at this level and are left empty; results are
/// deduplicated by referenced SOP Instance UID.
fn extract_plan_overview_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    fn prim_str(item: &dicom_object::mem::InMemDicomObject, tag: Tag) -> String {
        item.element(tag)
            .ok()
            .and_then(|e| match e.value() {
                DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                _ => None,
            })
            .unwrap_or_default()
    }

    let Ok(po_elem) = obj.element(TAG_PLAN_OVERVIEW_SEQ) else {
        return result;
    };
    let DicomValue::Sequence(po_seq) = po_elem.value() else {
        return result;
    };

    for po_item in po_seq.items() {
        for nested_tag in &[TAG_REF_STRUCTURE_SET_SEQ, TAG_REF_IMAGE_SEQ] {
            let Ok(nested_elem) = po_item.element(*nested_tag) else {
                continue;
            };
            let DicomValue::Sequence(nested_seq) = nested_elem.value() else {
                continue;
            };
            for ref_item in nested_seq.items() {
                let sop_uid = prim_str(ref_item, TAG_REF_SOP_INSTANCE_UID);
                if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                    continue;
                }
                let class_uid = prim_str(ref_item, TAG_REF_SOP_CLASS_UID);
                result.push((sop_uid, class_uid, String::new(), String::new()));
            }
        }
    }
    result
}

/// Extract RTIMAGE references from an RTPLAN via BeamSequence (300A,00B0).
/// Study/series UIDs are not available in these sequences and are left empty.
fn extract_rtplan_image_refs(
    obj: &dicom_object::DefaultDicomObject,
    inner_seq_tag: Tag,
) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    let Ok(beam_elem) = obj.element(TAG_BEAM_SEQ) else {
        return result;
    };
    let DicomValue::Sequence(beam_seq) = beam_elem.value() else {
        return result;
    };

    for beam_item in beam_seq.items() {
        let Ok(inner_elem) = beam_item.element(inner_seq_tag) else {
            continue;
        };
        let DicomValue::Sequence(inner_seq) = inner_elem.value() else {
            continue;
        };

        for ref_item in inner_seq.items() {
            let sop_uid = ref_item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                continue;
            }
            let class_uid = ref_item
                .element(TAG_REF_SOP_CLASS_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            result.push((sop_uid, class_uid, String::new(), String::new()));
        }
    }
    result
}

/// Extract image references from a Spatial Registration object via:
///   RegistrationSequence (0070,0308) → items → ReferencedImageSequence (0008,1140)
fn extract_spatial_reg_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    let Ok(reg_elem) = obj.element(TAG_REGISTRATION_SEQ) else {
        return result;
    };
    let DicomValue::Sequence(reg_seq) = reg_elem.value() else {
        return result;
    };

    for reg_item in reg_seq.items() {
        let Ok(img_elem) = reg_item.element(TAG_REF_IMAGE_SEQ) else {
            continue;
        };
        let DicomValue::Sequence(img_seq) = img_elem.value() else {
            continue;
        };

        for ref_item in img_seq.items() {
            let sop_uid = ref_item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                continue;
            }
            let class_uid = ref_item
                .element(TAG_REF_SOP_CLASS_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            result.push((sop_uid, class_uid, String::new(), String::new()));
        }
    }
    result
}

/// Extract references from a Structured Report (SR/KO) by recursively walking the
/// Content Sequence (0040,A730) tree. Any content item may carry a Referenced SOP
/// Sequence (0008,1199) holding Referenced SOP Class/Instance UID pairs — typically
/// IMAGE, COMPOSITE or WAVEFORM content items, and the KO document's own referenced
/// objects. Study/series UIDs are not carried in the content tree and are left empty.
fn extract_sr_content_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    fn prim_str(item: &dicom_object::mem::InMemDicomObject, tag: Tag) -> String {
        item.element(tag)
            .ok()
            .and_then(|e| match e.value() {
                DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Pull Referenced SOP Class/Instance UID pairs from a Referenced SOP Sequence
    /// (0008,1199) held directly by `item`.
    fn collect_ref_sop(
        item: &dicom_object::mem::InMemDicomObject,
        seen: &mut HashSet<String>,
        result: &mut Vec<RefTuple>,
    ) {
        let Ok(elem) = item.element(TAG_REF_SOP_SEQ) else {
            return;
        };
        let DicomValue::Sequence(seq) = elem.value() else {
            return;
        };
        for ref_item in seq.items() {
            let sop_uid = prim_str(ref_item, TAG_REF_SOP_INSTANCE_UID);
            if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                continue;
            }
            let class_uid = prim_str(ref_item, TAG_REF_SOP_CLASS_UID);
            result.push((sop_uid, class_uid, String::new(), String::new()));
        }
    }

    /// Recursively walk a Content Sequence's items, collecting references from each
    /// item and descending into any nested Content Sequence.
    fn walk(
        items: &[dicom_object::mem::InMemDicomObject],
        seen: &mut HashSet<String>,
        result: &mut Vec<RefTuple>,
    ) {
        for item in items {
            collect_ref_sop(item, seen, result);
            if let Ok(child_elem) = item.element(TAG_CONTENT_SEQ)
                && let DicomValue::Sequence(child_seq) = child_elem.value()
            {
                walk(child_seq.items(), seen, result);
            }
        }
    }

    if let Ok(root_elem) = obj.element(TAG_CONTENT_SEQ)
        && let DicomValue::Sequence(root_seq) = root_elem.value()
    {
        walk(root_seq.items(), &mut seen, &mut result);
    }

    result
}

/// Extract references from the General Reference Module, falling back to the
/// Common Instance Reference Module if the General Reference Module yields nothing.
/// Extract references from the General Reference Module AND the Common Instance
/// Reference Module, merging and deduplicating the results.
///
/// Both modules are always evaluated independently — they can both be present and
/// carry different references.  The Common Instance Reference Module results are
/// collected first because they carry study/series UIDs; General Reference Module
/// entries for the same SOP UID are then skipped to keep the richer entry.
fn extract_general_or_common_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    // 1. Common Instance Reference Module — provides study/series context.
    for r in extract_common_instance_refs(obj) {
        if seen.insert(r.0.clone()) {
            result.push(r);
        }
    }

    // 2. General Reference Module — flat, no study/series context.
    //    Only add UIDs not already covered by the Common module above.
    for seq_tag in &[
        TAG_REF_IMAGE_SEQ,
        TAG_REF_INSTANCE_SEQ,
        TAG_SOURCE_IMAGE_SEQ,
    ] {
        let Ok(elem) = obj.element(*seq_tag) else {
            continue;
        };
        let DicomValue::Sequence(seq) = elem.value() else {
            continue;
        };
        for item in seq.items() {
            let sop_uid = item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                continue;
            }
            let class_uid = item
                .element(TAG_REF_SOP_CLASS_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            result.push((sop_uid, class_uid, String::new(), String::new()));
        }
    }

    result
}

// ---------------------------------------------------------------------------
// Top-level parse entry point
// ---------------------------------------------------------------------------

/// Open a DICOM file up to `stop_tag`, trying Part-10 (Auto) first and falling
/// back to a preamble-less dataset (Never) for files stored without a preamble.
fn open_until(path: &Path, stop_tag: Tag) -> Option<dicom_object::DefaultDicomObject> {
    OpenFileOptions::new()
        .read_until(stop_tag)
        .open_file(path)
        .ok()
        .or_else(|| {
            OpenFileOptions::new()
                .read_preamble(ReadPreamble::Never)
                .read_until(stop_tag)
                .open_file(path)
                .ok()
        })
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
    const TAG_STOP_RTPLAN: Tag = Tag(0x3010, 0x0078); // just past TreatmentSite (3010,0077)
    const TAG_STOP_RTREF: Tag = Tag(0x300C, 0x0061); // just past ReferencedStructureSetSequence (300C,0060)
    const TAG_STOP_RTDOSE: Tag = Tag(0x300C, 0x0117); // just past PlanOverviewSequence (300C,0116)

    // Read once to the default depth. Modality (0008,0060) sits far before TAG_STOP_DEFAULT,
    // so this single read already tells us the modality — and for every modality except
    // RT Plan / RT Dose / RT Image (which need deeper reference sequences), the default depth
    // is also the correct final depth. Crucially this keeps RTSTRUCT stopped before its heavy
    // contour/ROI sequences (3006,0020+). Only the three RT modalities that carry references
    // past the default stop pay for a second, deeper read below.
    let mut obj = open_until(path, TAG_STOP_DEFAULT)?;

    let modality = get_str(&obj, TAG_MODALITY);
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
        patient_id: get_str(&obj, TAG_PATIENT_ID),
        patient_name: get_str(&obj, TAG_PATIENT_NAME),
        patient_birth_date: get_str(&obj, TAG_PATIENT_BIRTH_DATE),
        patient_sex: get_str(&obj, TAG_PATIENT_SEX),
        study_instance_uid: get_str(&obj, TAG_STUDY_INSTANCE_UID),
        study_date: get_str(&obj, TAG_STUDY_DATE),
        study_description: get_str(&obj, TAG_STUDY_DESCRIPTION),
        accession_number: get_str(&obj, TAG_ACCESSION_NUMBER),
        series_instance_uid: get_str(&obj, TAG_SERIES_INSTANCE_UID),
        series_number: get_str(&obj, TAG_SERIES_NUMBER),
        modality: get_str(&obj, TAG_MODALITY),
        series_description: get_str(&obj, TAG_SERIES_DESCRIPTION),
        sop_instance_uid: get_str(&obj, TAG_SOP_INSTANCE_UID),
        sop_class_uid: get_str(&obj, TAG_SOP_CLASS_UID),
        instance_number: get_str(&obj, TAG_INSTANCE_NUMBER),
        structure_set_label: get_str(&obj, TAG_STRUCTURE_SET_LABEL),
        structure_set_name: get_str(&obj, TAG_STRUCTURE_SET_NAME),
        structure_set_date: get_str(&obj, TAG_STRUCTURE_SET_DATE),
        structure_set_time: get_str(&obj, TAG_STRUCTURE_SET_TIME),
        rt_plan_label: get_str(&obj, TAG_RT_PLAN_LABEL),
        rt_plan_name: get_str(&obj, TAG_RT_PLAN_NAME),
        rt_plan_description: get_str(&obj, TAG_RT_PLAN_DESCRIPTION),
        rt_plan_date: get_str(&obj, TAG_RT_PLAN_DATE),
        rt_plan_time: get_str(&obj, TAG_RT_PLAN_TIME),
        plan_intent: get_str(&obj, TAG_PLAN_INTENT),
        treatment_site: get_str(&obj, TAG_TREATMENT_SITE),
        content_date: get_str(&obj, TAG_CONTENT_DATE),
        content_time: get_str(&obj, TAG_CONTENT_TIME),
        dose_type: get_str(&obj, TAG_DOSE_TYPE),
        dose_comment: get_str(&obj, TAG_DOSE_COMMENT),
        dose_summation_type: get_str(&obj, TAG_DOSE_SUMMATION_TYPE),
        image_position_patient: get_str(&obj, TAG_IMAGE_POSITION_PATIENT),
        rows: get_str(&obj, TAG_ROWS),
        columns: get_str(&obj, TAG_COLUMNS),
    };

    if record.study_instance_uid.is_empty()
        || record.series_instance_uid.is_empty()
        || record.sop_instance_uid.is_empty()
    {
        return None;
    }

    let mut references: Vec<(String, String, Vec<RefTuple>)> = Vec::new();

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
            extract_sequence_refs(&obj, TAG_REF_STRUCTURE_SET_SEQ),
        ));
        references.push((
            "(300A,00CA)".into(),
            "PlannedVerificationImageSequence".into(),
            extract_rtplan_image_refs(&obj, TAG_PLANNED_VERIF_IMAGE_SEQ),
        ));
        references.push((
            "(300C,0042)".into(),
            "ReferencedReferenceImageSequence".into(),
            extract_rtplan_image_refs(&obj, TAG_REF_REF_IMAGE_SEQ),
        ));
    }
    if is_rtdose(&record.modality) {
        references.push((
            "(300C,0002)".into(),
            "ReferencedRTPlanSequence".into(),
            extract_sequence_refs(&obj, TAG_REF_RT_PLAN_SEQ),
        ));
        references.push((
            "(300C,0060)".into(),
            "ReferencedStructureSetSequence".into(),
            extract_sequence_refs(&obj, TAG_REF_STRUCTURE_SET_SEQ),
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
            extract_sequence_refs(&obj, TAG_REF_RT_PLAN_SEQ),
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

// ---------------------------------------------------------------------------
// Build instance attributes from a record
// ---------------------------------------------------------------------------

pub(super) fn instance_attributes_from_record(
    rec: &InstanceRecord,
    modality: &str,
) -> Vec<DicomAttribute> {
    let mut attrs = vec![
        DicomAttribute::new("(0008,0018)", "SOPInstanceUID", &rec.sop_instance_uid),
        DicomAttribute::new("(0008,0016)", "SOPClassUID", &rec.sop_class_uid),
        DicomAttribute::new("(0020,0013)", "InstanceNumber", &rec.instance_number),
    ];
    if is_rtstruct(modality) {
        attrs.extend([
            DicomAttribute::new("(3006,0002)", "StructureSetLabel", &rec.structure_set_label),
            DicomAttribute::new("(3006,0004)", "StructureSetName", &rec.structure_set_name),
            DicomAttribute::new("(3006,0008)", "StructureSetDate", &rec.structure_set_date),
            DicomAttribute::new("(3006,0009)", "StructureSetTime", &rec.structure_set_time),
        ]);
    }
    if is_rtplan(modality) {
        attrs.extend([
            DicomAttribute::new("(300A,0002)", "RTPlanLabel", &rec.rt_plan_label),
            DicomAttribute::new("(300A,0003)", "RTPlanName", &rec.rt_plan_name),
            DicomAttribute::new("(300A,0004)", "RTPlanDescription", &rec.rt_plan_description),
            DicomAttribute::new("(300A,0006)", "RTPlanDate", &rec.rt_plan_date),
            DicomAttribute::new("(300A,0007)", "RTPlanTime", &rec.rt_plan_time),
            DicomAttribute::new("(300A,000A)", "PlanIntent", &rec.plan_intent),
            DicomAttribute::new("(3010,0077)", "TreatmentSite", &rec.treatment_site),
        ]);
    }
    if is_rtdose(modality) {
        attrs.extend([
            DicomAttribute::new("(0008,0023)", "ContentDate", &rec.content_date),
            DicomAttribute::new("(0008,0033)", "ContentTime", &rec.content_time),
            DicomAttribute::new("(3004,0004)", "DoseType", &rec.dose_type),
            DicomAttribute::new("(3004,0006)", "DoseComment", &rec.dose_comment),
            DicomAttribute::new("(3004,000A)", "DoseSummationType", &rec.dose_summation_type),
        ]);
    }
    if is_image_modality(modality) {
        attrs.extend([
            DicomAttribute::new(
                "(0020,0032)",
                "ImagePositionPatient",
                &rec.image_position_patient,
            ),
            DicomAttribute::new("(0028,0010)", "Rows", &rec.rows),
            DicomAttribute::new("(0028,0011)", "Columns", &rec.columns),
        ]);
    }
    attrs.retain(|a| !a.value.is_empty());
    attrs
}

// ---------------------------------------------------------------------------
// Group flat records into Patient/Study/Series/Instance hierarchy
// ---------------------------------------------------------------------------

pub(super) fn group_into_patients(records: Vec<InstanceRecord>) -> Vec<Patient> {
    let mut patient_map: HashMap<String, (Patient, HashMap<String, usize>)> = HashMap::new();

    for rec in records {
        let (patient, study_map) = patient_map
            .entry(rec.patient_id.clone())
            .or_insert_with(|| {
                let p = Patient {
                    patient_id: rec.patient_id.clone(),
                    patient_name: rec.patient_name.clone(),
                    birth_date: rec.patient_birth_date.clone(),
                    sex: rec.patient_sex.clone(),
                    studies: Vec::new(),
                    attributes: vec![
                        DicomAttribute::new("(0010,0010)", "PatientName", &rec.patient_name),
                        DicomAttribute::new("(0010,0020)", "PatientID", &rec.patient_id),
                        DicomAttribute::new(
                            "(0010,0030)",
                            "PatientBirthDate",
                            &rec.patient_birth_date,
                        ),
                        DicomAttribute::new("(0010,0040)", "PatientSex", &rec.patient_sex),
                    ],
                };
                (p, HashMap::new())
            });

        let study_idx = *study_map
            .entry(rec.study_instance_uid.clone())
            .or_insert_with(|| {
                let idx = patient.studies.len();
                patient.studies.push(Study {
                    study_instance_uid: rec.study_instance_uid.clone(),
                    study_date: rec.study_date.clone(),
                    study_description: rec.study_description.clone(),
                    accession_number: rec.accession_number.clone(),
                    series: Vec::new(),
                    attributes: vec![
                        DicomAttribute::new(
                            "(0020,000D)",
                            "StudyInstanceUID",
                            &rec.study_instance_uid,
                        ),
                        DicomAttribute::new("(0008,0020)", "StudyDate", &rec.study_date),
                        DicomAttribute::new(
                            "(0008,1030)",
                            "StudyDescription",
                            &rec.study_description,
                        ),
                        DicomAttribute::new(
                            "(0008,0050)",
                            "AccessionNumber",
                            &rec.accession_number,
                        ),
                    ],
                    load_state: LoadState::NotLoaded,
                });
                idx
            });

        let study = &mut patient.studies[study_idx];

        let series_pos = study
            .series
            .iter()
            .position(|s| s.series_instance_uid == rec.series_instance_uid);
        let series_idx = series_pos.unwrap_or_else(|| {
            let idx = study.series.len();
            study.series.push(Series {
                series_instance_uid: rec.series_instance_uid.clone(),
                series_number: rec.series_number.clone(),
                modality: rec.modality.clone(),
                series_description: rec.series_description.clone(),
                series_date: rec.content_date.clone(),
                series_time: rec.content_time.clone(),
                instances: Vec::new(),
                attributes: vec![
                    DicomAttribute::new(
                        "(0020,000E)",
                        "SeriesInstanceUID",
                        &rec.series_instance_uid,
                    ),
                    DicomAttribute::new("(0020,0011)", "SeriesNumber", &rec.series_number),
                    DicomAttribute::new("(0008,0060)", "Modality", &rec.modality),
                    DicomAttribute::new(
                        "(0008,103E)",
                        "SeriesDescription",
                        &rec.series_description,
                    ),
                ],
                number_of_series_related_instances: None,
                load_state: LoadState::NotLoaded,
            });
            idx
        });

        study.series[series_idx].instances.push(Instance {
            sop_instance_uid: rec.sop_instance_uid.clone(),
            sop_class_uid: rec.sop_class_uid.clone(),
            instance_number: rec.instance_number.clone(),
            attributes: instance_attributes_from_record(&rec, &rec.modality),
        });
    }

    patient_map.into_values().map(|(p, _)| p).collect()
}

// ---------------------------------------------------------------------------
// StudyQuery filtering
// ---------------------------------------------------------------------------

pub(super) fn record_matches_query(rec: &InstanceRecord, query: &StudyQuery) -> bool {
    if let Some(pn) = &query.patient_name
        && !pn.is_empty()
        && !matches_wildcard(pn, &rec.patient_name)
    {
        return false;
    }
    if let Some(pid) = &query.patient_id
        && !pid.is_empty()
        && !matches_wildcard(pid, &rec.patient_id)
    {
        return false;
    }
    if let Some(modality) = &query.modality
        && !modality.is_empty()
        && !rec.modality.eq_ignore_ascii_case(modality)
    {
        return false;
    }
    if let Some(acc) = &query.accession_number
        && !acc.is_empty()
        && !matches_wildcard(acc, &rec.accession_number)
    {
        return false;
    }
    if let Some(desc) = &query.study_description
        && !desc.is_empty()
        && !matches_wildcard(desc, &rec.study_description)
    {
        return false;
    }
    if let Some(from) = &query.date_from
        && !from.is_empty()
        && !rec.study_date.is_empty()
        && rec.study_date.as_str() < from.as_str()
    {
        return false;
    }
    if let Some(to) = &query.date_to
        && !to.is_empty()
        && !rec.study_date.is_empty()
        && rec.study_date.as_str() > to.as_str()
    {
        return false;
    }
    true
}

fn matches_wildcard(pattern: &str, value: &str) -> bool {
    let value_upper = value.to_uppercase();
    let pattern_upper = pattern.to_uppercase();
    wildcard_match(&pattern_upper, &value_upper)
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    wildcard_match_inner(&p, &v)
}

fn wildcard_match_inner(p: &[char], v: &[char]) -> bool {
    match (p.first(), v.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            wildcard_match_inner(&p[1..], v) || (!v.is_empty() && wildcard_match_inner(p, &v[1..]))
        }
        (Some('?'), Some(_)) => wildcard_match_inner(&p[1..], &v[1..]),
        (Some(pc), Some(vc)) if pc == vc => wildcard_match_inner(&p[1..], &v[1..]),
        _ => false,
    }
}

#[cfg(test)]
mod ko_ref_tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    fn ref_sop_item(class_uid: &str, inst_uid: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_REF_SOP_CLASS_UID, VR::UI, class_uid),
            DataElement::new(TAG_REF_SOP_INSTANCE_UID, VR::UI, inst_uid),
        ])
    }

    fn content_item(value_type: &str, class_uid: &str, inst_uid: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(Tag(0x0040, 0xA040), VR::CS, value_type),
            DataElement::new(
                TAG_REF_SOP_SEQ,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(vec![ref_sop_item(
                    class_uid, inst_uid,
                )])),
            ),
        ])
    }

    #[test]
    fn ko_real_file_refs() {
        let path = "/mnt/data/dcm/1.2.276.0.20.1.4.92.176525121514.35684.1758801056.252962.0.dcm";
        let obj = dicom_object::open_file(path).unwrap();
        let refs = extract_sr_content_refs(&obj);
        eprintln!("extract_sr_content_refs -> {} refs", refs.len());
        for r in refs.iter().take(3) {
            eprintln!("  {} ({})", r.0, r.1);
        }
        let parsed = super::parse_dicom_file(std::path::Path::new(path), path);
        match &parsed {
            Some(p) => {
                eprintln!("modality = {}", p.record.modality);
                for (tag, name, list) in &p.references {
                    eprintln!("  {tag} {name}: {} refs", list.len());
                }
            }
            None => eprintln!("parse_dicom_file returned None"),
        }
    }

    #[test]
    fn ko_collects_image_and_composite_refs() {
        // Root KO content sequence with one IMAGE and one COMPOSITE content item.
        let content_seq = DataSetSequence::from(vec![
            content_item("IMAGE", "1.2.840.10008.5.1.4.1.1.2", "1.11.image"),
            content_item(
                "COMPOSITE",
                "1.2.840.10008.5.1.4.1.1.481.3",
                "1.22.composite",
            ),
        ]);
        let inner = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_CONTENT_SEQ,
            VR::SQ,
            DicomValue::Sequence(content_seq),
        )]);
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.88.59")
            .media_storage_sop_instance_uid("1.0.ko")
            .transfer_syntax("1.2.840.10008.1.2.1")
            .build()
            .unwrap();
        let obj = inner.with_exact_meta(meta);

        let refs = extract_sr_content_refs(&obj);
        let uids: Vec<&str> = refs.iter().map(|r| r.0.as_str()).collect();
        eprintln!("collected refs: {uids:?}");
        assert!(uids.contains(&"1.11.image"), "IMAGE ref missing: {uids:?}");
        assert!(
            uids.contains(&"1.22.composite"),
            "COMPOSITE ref missing: {uids:?}"
        );
    }

    #[test]
    fn plan_overview_nested_struct_set_ref_extracted() {
        // Plan Overview Sequence (300C,0116) → item → Referenced Structure Set
        // Sequence (300C,0060) → item → Referenced SOP Instance UID.
        let ss_seq = DataSetSequence::from(vec![ref_sop_item(
            "1.2.840.10008.5.1.4.1.1.481.3",
            "1.22.rtstruct",
        )]);
        let po_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_STRUCTURE_SET_SEQ,
            VR::SQ,
            DicomValue::Sequence(ss_seq),
        )]);
        let root = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_PLAN_OVERVIEW_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![po_item])),
        )]);
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.481.2") // RT Dose
            .media_storage_sop_instance_uid("1.0.dose")
            .transfer_syntax("1.2.840.10008.1.2.1")
            .build()
            .unwrap();
        let obj = root.with_exact_meta(meta);

        let refs = extract_plan_overview_refs(&obj);
        let uids: Vec<&str> = refs.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(uids, vec!["1.22.rtstruct"]);
    }
}
