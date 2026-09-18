use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;

use super::record::RefTuple;

// ---------------------------------------------------------------------------
// DICOM tag constants (reference sequences)
// ---------------------------------------------------------------------------

// Reference sequences (RT chain)
/// Reachable from `parser::mod` (`parse_dicom_file` passes these to the extractors
/// below), unlike the rest of this file's tags which are only used locally.
pub(super) const TAG_REF_STRUCTURE_SET_SEQ: Tag = Tag(0x300C, 0x0060); // RTPLAN → RTSTRUCT
pub(super) const TAG_REF_RT_PLAN_SEQ: Tag = Tag(0x300C, 0x0002); // RTDOSE → RTPLAN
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
// RTPLAN → RTIMAGE references (nested inside BeamSequence, or IonBeamSequence
// in an RT Ion Plan)
const TAG_BEAM_SEQ: Tag = Tag(0x300A, 0x00B0); // BeamSequence
const TAG_ION_BEAM_SEQ: Tag = Tag(0x300A, 0x03A2); // IonBeamSequence
/// Reachable from `parser::mod` (`parse_dicom_file` passes these to
/// `extract_rtplan_image_refs`).
pub(super) const TAG_PLANNED_VERIF_IMAGE_SEQ: Tag = Tag(0x300A, 0x00CA); // PlannedVerificationImageSequence
pub(super) const TAG_REF_REF_IMAGE_SEQ: Tag = Tag(0x300C, 0x0042); // ReferencedReferenceImageSequence
// Structured Report (SR/KO) content tree
const TAG_CONTENT_SEQ: Tag = Tag(0x0040, 0xA730); // ContentSequence (recursive)
const TAG_REF_SOP_SEQ: Tag = Tag(0x0008, 0x1199); // ReferencedSOPSequence (within a content item)

// ---------------------------------------------------------------------------
// Reference extractors
// ---------------------------------------------------------------------------

/// Extract all reference tuples from a flat top-level DICOM sequence.
/// Study and series UIDs are left empty (not available in these sequences).
pub(super) fn extract_sequence_refs(
    obj: &dicom_object::DefaultDicomObject,
    seq_tag: Tag,
) -> Vec<RefTuple> {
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
pub(super) fn extract_common_instance_refs(
    obj: &dicom_object::DefaultDicomObject,
) -> Vec<RefTuple> {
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
pub(super) fn extract_rtstruct_image_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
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
pub(super) fn extract_plan_overview_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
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

/// Extract RTIMAGE references from an RTPLAN via BeamSequence (300A,00B0), or
/// an RT Ion Plan via IonBeamSequence (300A,03A2).
/// Study/series UIDs are not available in these sequences and are left empty.
pub(super) fn extract_rtplan_image_refs(
    obj: &dicom_object::DefaultDicomObject,
    inner_seq_tag: Tag,
) -> Vec<RefTuple> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<RefTuple> = Vec::new();

    let Ok(beam_elem) = obj
        .element(TAG_BEAM_SEQ)
        .or_else(|_| obj.element(TAG_ION_BEAM_SEQ))
    else {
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
pub(super) fn extract_spatial_reg_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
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
pub(super) fn extract_sr_content_refs(obj: &dicom_object::DefaultDicomObject) -> Vec<RefTuple> {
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
pub(super) fn extract_general_or_common_refs(
    obj: &dicom_object::DefaultDicomObject,
) -> Vec<RefTuple> {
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

    // End-to-end reference extraction against a real KO/SR file. No-op unless
    // KO_TEST_FILE points at a DICOM KO or SR on disk, so it never runs in CI but
    // is handy for validating against clinical data locally.
    #[test]
    fn ko_real_file_refs() {
        let Ok(path) = std::env::var("KO_TEST_FILE") else {
            return;
        };
        let obj = dicom_object::open_file(&path).expect("open KO file");
        let refs = extract_sr_content_refs(&obj);
        eprintln!("extract_sr_content_refs -> {} refs", refs.len());
        for r in refs.iter().take(3) {
            eprintln!("  {} ({})", r.0, r.1);
        }
        assert!(!refs.is_empty(), "no SR content references extracted");

        let parsed = super::super::parse_dicom_file(std::path::Path::new(&path), &path)
            .expect("parse_dicom_file returned None");
        eprintln!("modality = {}", parsed.record.modality);
        for (tag, name, list) in &parsed.references {
            eprintln!("  {tag} {name}: {} refs", list.len());
        }
        assert!(
            !parsed.references.is_empty(),
            "no reference groups on parsed record"
        );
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
