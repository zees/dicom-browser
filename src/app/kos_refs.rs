//! What a Key Object Selection document references.
//!
//! Shared by the KOS viewer (`kos_worker`), which resolves and loads the
//! references, and the RT bundle sweep, which keeps them to recognise dose
//! baselines (plan-73) — so both read a KOS the same way.
//!
//! References are read primarily from Current Requested Procedure Evidence
//! Sequence (0040,A375), which carries full Study/Series/SOP context. A
//! minimal KOS lacking that sequence falls back to the SR content tree
//! (0040,A730 → Referenced SOP Sequence), whose SOP UIDs are then resolved to
//! Study/Series via the local reference index when one is available.

use std::collections::HashSet;

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::mem::InMemDicomObject;
use log::warn;

use crate::backend::references::ReferenceQueryable;
use crate::model::KosRefInfo;

const TAG_EVIDENCE_SEQ: Tag = Tag(0x0040, 0xA375); // CurrentRequestedProcedureEvidenceSequence
const TAG_CONTENT_SEQ: Tag = Tag(0x0040, 0xA730); // ContentSequence (recursive)
const TAG_REF_SERIES_SEQ: Tag = Tag(0x0008, 0x1115); // ReferencedSeriesSequence
const TAG_REF_SOP_SEQ: Tag = Tag(0x0008, 0x1199); // ReferencedSOPSequence
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_REF_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REF_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);

/// Resolve a single KOS object's referenced instances. Prefers the
/// self-contained hierarchy in the evidence sequence; falls back to the
/// content-tree SOP references, resolved against the local index when
/// `ref_backend` is given (unresolved ones keep empty study/series UIDs).
pub(in crate::app) fn extract_references(
    obj: &InMemDicomObject,
    kos_sop_uid: &str,
    ref_backend: Option<&dyn ReferenceQueryable>,
) -> Vec<KosRefInfo> {
    let mut refs = extract_evidence_refs(obj);
    if refs.is_empty() {
        refs = extract_content_refs(obj);
        if let Some(rb) = ref_backend {
            for r in &mut refs {
                if r.study_uid.is_empty() || r.series_uid.is_empty() {
                    match rb.study_series_for_sop(&r.sop_uid) {
                        Ok(Some((study, series))) => {
                            r.study_uid = study;
                            r.series_uid = series;
                        }
                        Ok(None) => {}
                        Err(e) => warn!("KOS: study/series lookup failed for {}: {e}", r.sop_uid),
                    }
                }
            }
        }
    }
    // The KOS never references itself; guard against a degenerate self-loop.
    refs.retain(|r| r.sop_uid != kos_sop_uid);
    refs
}

/// Parse Current Requested Procedure Evidence Sequence (0040,A375):
/// study → Referenced Series Sequence → series → Referenced SOP Sequence → SOP.
fn extract_evidence_refs(obj: &InMemDicomObject) -> Vec<KosRefInfo> {
    let mut out: Vec<KosRefInfo> = Vec::new();
    let mut seen = HashSet::new();

    let Some(study_items) = sequence_items(obj, TAG_EVIDENCE_SEQ) else {
        return out;
    };
    for study_item in study_items {
        let study_uid = prim_str(study_item, TAG_STUDY_INSTANCE_UID);
        let Some(series_items) = sequence_items(study_item, TAG_REF_SERIES_SEQ) else {
            continue;
        };
        for series_item in series_items {
            let series_uid = prim_str(series_item, TAG_SERIES_INSTANCE_UID);
            let Some(sop_items) = sequence_items(series_item, TAG_REF_SOP_SEQ) else {
                continue;
            };
            for sop_item in sop_items {
                let sop_uid = prim_str(sop_item, TAG_REF_SOP_INSTANCE_UID);
                if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                    continue;
                }
                out.push(KosRefInfo {
                    sop_class_uid: prim_str(sop_item, TAG_REF_SOP_CLASS_UID),
                    sop_uid,
                    study_uid: study_uid.clone(),
                    series_uid: series_uid.clone(),
                });
            }
        }
    }
    out
}

/// Walk the SR Content Sequence (0040,A730) recursively, collecting the SOP
/// references in each item's Referenced SOP Sequence (0008,1199). Study/series
/// context is not present in the content tree and is left empty.
fn extract_content_refs(obj: &InMemDicomObject) -> Vec<KosRefInfo> {
    fn walk(items: &[InMemDicomObject], seen: &mut HashSet<String>, out: &mut Vec<KosRefInfo>) {
        for item in items {
            if let Some(sop_items) = sequence_items(item, TAG_REF_SOP_SEQ) {
                for sop_item in sop_items {
                    let sop_uid = prim_str(sop_item, TAG_REF_SOP_INSTANCE_UID);
                    if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                        continue;
                    }
                    out.push(KosRefInfo {
                        sop_class_uid: prim_str(sop_item, TAG_REF_SOP_CLASS_UID),
                        sop_uid,
                        study_uid: String::new(),
                        series_uid: String::new(),
                    });
                }
            }
            if let Some(children) = sequence_items(item, TAG_CONTENT_SEQ) {
                walk(children, seen, out);
            }
        }
    }

    let mut out = Vec::new();
    if let Some(root) = sequence_items(obj, TAG_CONTENT_SEQ) {
        walk(root, &mut HashSet::new(), &mut out);
    }
    out
}

fn sequence_items(item: &InMemDicomObject, tag: Tag) -> Option<&[InMemDicomObject]> {
    match item.element(tag).ok()?.value() {
        DicomValue::Sequence(seq) => Some(seq.items()),
        _ => None,
    }
}

fn prim_str(item: &InMemDicomObject, tag: Tag) -> String {
    item.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

#[cfg(test)]
pub(in crate::app) mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};

    pub(in crate::app) fn ui(tag: Tag, val: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, VR::UI, val)
    }

    pub(in crate::app) fn seq(
        tag: Tag,
        items: Vec<InMemDicomObject>,
    ) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        )
    }

    pub(in crate::app) fn ref_sop(class_uid: &str, inst_uid: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            ui(TAG_REF_SOP_CLASS_UID, class_uid),
            ui(TAG_REF_SOP_INSTANCE_UID, inst_uid),
        ])
    }

    /// A KOS body whose evidence sequence lists `refs` as `(class, sop)` in
    /// one study and series.
    pub(in crate::app) fn evidence(
        study: &str,
        series: &str,
        refs: &[(&str, &str)],
    ) -> InMemDicomObject {
        let series_item = InMemDicomObject::from_element_iter(vec![
            ui(TAG_SERIES_INSTANCE_UID, series),
            seq(
                TAG_REF_SOP_SEQ,
                refs.iter().map(|(c, s)| ref_sop(c, s)).collect(),
            ),
        ]);
        let study_item = InMemDicomObject::from_element_iter(vec![
            ui(TAG_STUDY_INSTANCE_UID, study),
            seq(TAG_REF_SERIES_SEQ, vec![series_item]),
        ]);
        InMemDicomObject::from_element_iter(vec![seq(TAG_EVIDENCE_SEQ, vec![study_item])])
    }

    pub(in crate::app) fn content_tree(refs: &[(&str, &str)]) -> InMemDicomObject {
        let content_item = InMemDicomObject::from_element_iter(vec![seq(
            TAG_REF_SOP_SEQ,
            refs.iter().map(|(c, s)| ref_sop(c, s)).collect(),
        )]);
        InMemDicomObject::from_element_iter(vec![seq(TAG_CONTENT_SEQ, vec![content_item])])
    }

    const SOP_CT: &str = "1.2.840.10008.5.1.4.1.1.2";

    #[test]
    fn evidence_refs_carry_study_and_series() {
        let obj = evidence("1.study", "1.series.ct", &[(SOP_CT, "1.img.1")]);
        let refs = extract_references(&obj, "1.0.ko", None);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].study_uid, "1.study");
        assert_eq!(refs[0].series_uid, "1.series.ct");
    }

    #[test]
    fn content_tree_used_when_no_evidence_sequence() {
        let refs = extract_references(&content_tree(&[(SOP_CT, "1.img.2")]), "1.0.ko", None);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].sop_uid, "1.img.2");
        assert!(refs[0].study_uid.is_empty() && refs[0].series_uid.is_empty());
    }

    #[test]
    fn self_reference_is_dropped() {
        let obj = content_tree(&[("1.2.840.10008.5.1.4.1.1.88.59", "1.0.ko")]);
        assert!(extract_references(&obj, "1.0.ko", None).is_empty());
    }
}
