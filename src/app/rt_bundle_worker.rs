use log::{error, warn};
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::DefaultDicomObject;

use crate::backend::{DicomBackend, Series, is_rtdose, is_rtplan, is_rtstruct};
use crate::model::{RtBundle, RtDoseInfo, RtPlanInfo, RtStructInfo};

use super::types::TaskResult;

// ---------------------------------------------------------------------------
// DICOM tag constants
// ---------------------------------------------------------------------------

const TAG_RT_PLAN_LABEL: Tag = Tag(0x300A, 0x0002);
const TAG_RT_PLAN_NAME: Tag = Tag(0x300A, 0x0003);
const TAG_RT_PLAN_DATE: Tag = Tag(0x300A, 0x0006);
const TAG_RT_PLAN_TIME: Tag = Tag(0x300A, 0x0007);
const TAG_BEAM_SEQ: Tag = Tag(0x300A, 0x00B0);
const TAG_REF_STRUCT_SET_SEQ: Tag = Tag(0x300C, 0x0060); // RTPLAN → RTSTRUCT
const TAG_REF_RT_PLAN_SEQ: Tag = Tag(0x300C, 0x0002); // RTDOSE → RTPLAN
const TAG_STRUCT_SET_LABEL: Tag = Tag(0x3006, 0x0002);
const TAG_STRUCT_SET_DATE: Tag = Tag(0x3006, 0x0008);
const TAG_STRUCT_SET_TIME: Tag = Tag(0x3006, 0x0009);
const TAG_STRUCT_SET_ROI_SEQ: Tag = Tag(0x3006, 0x0020);
const TAG_DOSE_COMMENT: Tag = Tag(0x3004, 0x0006);
const TAG_DOSE_TYPE: Tag = Tag(0x3004, 0x0004);
const TAG_DOSE_SUMMATION_TYPE: Tag = Tag(0x3004, 0x000A);
const TAG_REF_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_PLAN_OVERVIEW_SEQ: Tag = Tag(0x300C, 0x0116); // RTDOSE Plan Overview Sequence

// ---------------------------------------------------------------------------
// Partial-read stop tags
// ---------------------------------------------------------------------------
//
// Discovery only needs a handful of header-level attributes and reference sequences
// from each instance, never the trailing payload. These stop tags are passed to
// `DicomBackend::get_instance_object_until`, whose `read_until` semantics stop at the
// first root element with tag `>= stop_tag` and exclude it. Each stop tag is chosen to
// include everything read below while skipping the heavy payload that follows.

/// RTSTRUCT: read through Structure Set ROI Sequence (3006,0020, used for the ROI
/// count) and Referenced Frame of Reference Sequence (3006,0010, the referenced
/// images), stopping before ROI Contour Sequence (3006,0039) — the large contour data.
const TAG_STOP_RTSTRUCT: Tag = Tag(0x3006, 0x0039);

/// RTPLAN: read through Referenced Structure Set Sequence (300C,0060). This also
/// covers Beam Sequence (300A,00B0), needed for the beam count. RT Plans carry no
/// bulk pixel payload, so the modest extra depth is acceptable.
const TAG_STOP_RTPLAN: Tag = Tag(0x300C, 0x0061);

/// RTDOSE: read through Plan Overview Sequence (300C,0116) — the farthest reference
/// sequence we consult, which may nest a Referenced Structure Set Sequence — stopping
/// well before Pixel Data (7FE0,0010).
const TAG_STOP_RTDOSE: Tag = Tag(0x300C, 0x0117);

// ---------------------------------------------------------------------------
// Internal lookup table
// ---------------------------------------------------------------------------

/// In-memory index of all discovered RT instances, built incrementally.
/// Key: SOP Instance UID → (study_uid, series_uid, sop_class_uid, modality)
type RtInstanceLookup = HashMap<String, (String, String, String, String)>;

// ---------------------------------------------------------------------------
// DICOM primitive helpers
// ---------------------------------------------------------------------------

fn prim_str(obj: &DefaultDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

fn seq_len(obj: &DefaultDicomObject, tag: Tag) -> usize {
    obj.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Sequence(seq) => Some(seq.items().len()),
            _ => None,
        })
        .unwrap_or(0)
}

/// Extract the first Referenced SOP Instance UID from a flat sequence tag.
fn first_ref_sop_uid(obj: &DefaultDicomObject, seq_tag: Tag) -> Option<String> {
    let elem = obj.element(seq_tag).ok()?;
    let DicomValue::Sequence(seq) = elem.value() else {
        return None;
    };
    let item = seq.items().first()?;
    let uid = item
        .element(TAG_REF_SOP_INSTANCE_UID)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })?;
    if uid.is_empty() { None } else { Some(uid) }
}

/// Extract the referenced RT Structure Set UID nested inside the Plan Overview
/// Sequence (300C,0116): each item may carry a Referenced Structure Set Sequence
/// (300C,0060) whose first item holds the Referenced SOP Instance UID (0008,1155).
///
/// Newer composite RT Dose objects place the structure-set link here instead of (or
/// in addition to) the top-level Referenced Structure Set Sequence, so this is used
/// as a fallback when the top-level reference is absent. Returns the first non-empty
/// UID found across the Plan Overview items.
fn plan_overview_ref_rtstruct_uid(obj: &DefaultDicomObject) -> Option<String> {
    let elem = obj.element(TAG_PLAN_OVERVIEW_SEQ).ok()?;
    let DicomValue::Sequence(po_seq) = elem.value() else {
        return None;
    };
    for po_item in po_seq.items() {
        let Ok(ss_elem) = po_item.element(TAG_REF_STRUCT_SET_SEQ) else {
            continue;
        };
        let DicomValue::Sequence(ss_seq) = ss_elem.value() else {
            continue;
        };
        for ss_item in ss_seq.items() {
            let uid = ss_item
                .element(TAG_REF_SOP_INSTANCE_UID)
                .ok()
                .and_then(|e| match e.value() {
                    DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            if !uid.is_empty() {
                return Some(uid);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Populate lookup from query results
// ---------------------------------------------------------------------------

fn populate_lookup_from_series(
    backend: &dyn DicomBackend,
    study_uid: &str,
    series_list: &[Series],
    modality_check: fn(&str) -> bool,
    modality_str: &str,
    lookup: &mut RtInstanceLookup,
) {
    for series in series_list.iter().filter(|s| modality_check(&s.modality)) {
        match backend.query_instances(study_uid, &series.series_instance_uid, modality_str) {
            Ok(instances) => {
                for inst in instances {
                    lookup.insert(
                        inst.sop_instance_uid.clone(),
                        (
                            study_uid.to_owned(),
                            series.series_instance_uid.clone(),
                            inst.sop_class_uid.clone(),
                            series.modality.clone(),
                        ),
                    );
                }
            }
            Err(e) => {
                warn!(
                    "[rt_bundle_worker] query_instances failed for series {}: {e}",
                    series.series_instance_uid
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Bundle label helper
// ---------------------------------------------------------------------------

fn compute_label(
    plan: Option<&RtPlanInfo>,
    doses: &[RtDoseInfo],
    structure_set: Option<&RtStructInfo>,
) -> String {
    RtBundle::compute_label(plan, doses, structure_set)
}

// ---------------------------------------------------------------------------
// RTSTRUCT retrieval helper (shared by Phase 1 and Phase 2 orphan handling)
// ---------------------------------------------------------------------------

fn fetch_rtstruct(
    backend: &dyn DicomBackend,
    sop_uid: &str,
    lookup: &RtInstanceLookup,
) -> Option<RtStructInfo> {
    let (study_uid, series_uid, sop_class_uid, _) = lookup.get(sop_uid)?;
    match backend.get_instance_object_until(
        study_uid,
        series_uid,
        sop_uid,
        sop_class_uid,
        TAG_STOP_RTSTRUCT,
    ) {
        Ok(obj) => {
            let ss_label = prim_str(&obj, TAG_STRUCT_SET_LABEL);
            let ss_date = prim_str(&obj, TAG_STRUCT_SET_DATE);
            let ss_time = prim_str(&obj, TAG_STRUCT_SET_TIME);
            let num_rois = seq_len(&obj, TAG_STRUCT_SET_ROI_SEQ);
            Some(RtStructInfo {
                sop_uid: sop_uid.to_owned(),
                study_uid: study_uid.clone(),
                series_uid: series_uid.clone(),
                sop_class_uid: sop_class_uid.clone(),
                ss_label,
                ss_date,
                ss_time,
                num_rois,
            })
        }
        Err(e) => {
            error!("[rt_bundle_worker] get_instance_object_until RTSTRUCT {sop_uid} failed: {e}");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

pub(super) fn run_rt_bundle_worker(
    backend: Arc<dyn DicomBackend>,
    study_uids: Vec<String>,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    // ------------------------------------------------------------------
    // Phase 1: RT Plan + RT Structure Set
    // ------------------------------------------------------------------

    // Query all series for every study in scope and cache the results.
    // Both Phase 1 and Phase 2 reuse this map — avoids redundant queries.
    let mut series_by_study: HashMap<String, Vec<Series>> = HashMap::new();
    for study_uid in &study_uids {
        match backend.query_series(study_uid) {
            Ok(series) => {
                series_by_study.insert(study_uid.clone(), series);
            }
            Err(e) => {
                warn!("[rt_bundle_worker] query_series failed for study {study_uid}: {e}");
                // Continue with other studies; partial results are fine.
            }
        }
    }

    if series_by_study.is_empty() {
        let _ = tx.send(TaskResult::RtBundlesError {
            message: "No series could be queried for the selected scope.".to_owned(),
        });
        ctx.request_repaint();
        return;
    }

    // Build in-memory lookup: SOP UID → (study, series, sop_class, modality)
    let mut lookup: RtInstanceLookup = HashMap::new();

    // Populate RTPLAN and RTSTRUCT instances into the lookup.
    for (study_uid, series) in &series_by_study {
        populate_lookup_from_series(
            backend.as_ref(),
            study_uid,
            series,
            is_rtplan,
            "RTPLAN",
            &mut lookup,
        );
        populate_lookup_from_series(
            backend.as_ref(),
            study_uid,
            series,
            is_rtstruct,
            "RTSTRUCT",
            &mut lookup,
        );
    }

    // Retrieve each RTPLAN object to extract plan metadata and the referenced RTSTRUCT UID.
    let rtplan_sop_uids: Vec<String> = lookup
        .iter()
        .filter(|(_, (_, _, _, m))| is_rtplan(m))
        .map(|(uid, _)| uid.clone())
        .collect();

    let mut rt_plan_infos: Vec<RtPlanInfo> = Vec::new();
    for sop_uid in &rtplan_sop_uids {
        let Some((study_uid, series_uid, sop_class_uid, _)) = lookup.get(sop_uid) else {
            continue;
        };
        match backend.get_instance_object_until(
            study_uid,
            series_uid,
            sop_uid,
            sop_class_uid,
            TAG_STOP_RTPLAN,
        ) {
            Ok(obj) => {
                let plan_label = prim_str(&obj, TAG_RT_PLAN_LABEL);
                let plan_name = prim_str(&obj, TAG_RT_PLAN_NAME);
                let plan_date = prim_str(&obj, TAG_RT_PLAN_DATE);
                let plan_time = prim_str(&obj, TAG_RT_PLAN_TIME);
                let num_beams = seq_len(&obj, TAG_BEAM_SEQ);
                let referenced_rtstruct_uid = first_ref_sop_uid(&obj, TAG_REF_STRUCT_SET_SEQ);
                rt_plan_infos.push(RtPlanInfo {
                    sop_uid: sop_uid.clone(),
                    study_uid: study_uid.clone(),
                    series_uid: series_uid.clone(),
                    sop_class_uid: sop_class_uid.clone(),
                    plan_label,
                    plan_name,
                    plan_date,
                    plan_time,
                    num_beams,
                    referenced_rtstruct_uid,
                });
            }
            Err(e) => {
                error!("[rt_bundle_worker] get_instance_object_until RTPLAN {sop_uid} failed: {e}");
            }
        }
    }

    // Retrieve RTSTRUCT objects that are referenced by at least one plan (and present in lookup).
    let mut rtstruct_infos: HashMap<String, RtStructInfo> = HashMap::new();
    let referenced_ss_uids: Vec<String> = rt_plan_infos
        .iter()
        .filter_map(|p| p.referenced_rtstruct_uid.as_deref())
        .filter(|uid| lookup.contains_key(*uid))
        .map(|uid| uid.to_owned())
        .collect();

    for ss_uid in &referenced_ss_uids {
        if rtstruct_infos.contains_key(ss_uid.as_str()) {
            continue; // already fetched (two plans may reference the same RTSTRUCT)
        }
        if let Some(info) = fetch_rtstruct(backend.as_ref(), ss_uid, &lookup) {
            rtstruct_infos.insert(ss_uid.clone(), info);
        }
    }

    // All RTSTRUCT UIDs referenced by any plan — used to exclude them from standalone bundles.
    // Built before bundle assembly so that even a failed fetch does not create a duplicate bundle.
    let rtstruct_claimed_by_plan: std::collections::HashSet<String> = rt_plan_infos
        .iter()
        .filter_map(|p| p.referenced_rtstruct_uid.clone())
        .collect();

    // Assemble Phase 1 bundles.
    let mut bundles: Vec<RtBundle> = Vec::new();

    for plan in rt_plan_infos {
        let structure_set = plan
            .referenced_rtstruct_uid
            .as_deref()
            .and_then(|uid| rtstruct_infos.get(uid).cloned());
        let label = compute_label(Some(&plan), &[], structure_set.as_ref());
        bundles.push(RtBundle {
            label,
            plan: Some(plan),
            structure_set,
            doses: vec![],
        });
    }

    // Any RTSTRUCT in the lookup that is NOT referenced by any plan → standalone bundle.
    let standalone_ss_uids: Vec<String> = lookup
        .iter()
        .filter(|(uid, (_, _, _, m))| {
            is_rtstruct(m) && !rtstruct_claimed_by_plan.contains(uid.as_str())
        })
        .map(|(uid, _)| uid.clone())
        .collect();

    for ss_uid in standalone_ss_uids {
        // Fetch the object only if we haven't already retrieved it above.
        let info = rtstruct_infos
            .get(&ss_uid)
            .cloned()
            .or_else(|| fetch_rtstruct(backend.as_ref(), &ss_uid, &lookup));
        let label = compute_label(None, &[], info.as_ref());
        bundles.push(RtBundle {
            label,
            plan: None,
            structure_set: info,
            doses: vec![],
        });
    }

    // Send Phase 1 result while Phase 2 starts loading.
    let _ = tx.send(TaskResult::RtBundlesPhase1 {
        bundles: bundles.clone(),
    });
    ctx.request_repaint();

    // ------------------------------------------------------------------
    // Phase 2: RT Dose
    // ------------------------------------------------------------------

    // Populate RTDOSE instances into the lookup.
    for (study_uid, series) in &series_by_study {
        populate_lookup_from_series(
            backend.as_ref(),
            study_uid,
            series,
            is_rtdose,
            "RTDOSE",
            &mut lookup,
        );
    }

    let rtdose_sop_uids: Vec<String> = lookup
        .iter()
        .filter(|(_, (_, _, _, m))| is_rtdose(m))
        .map(|(uid, _)| uid.clone())
        .collect();

    for sop_uid in &rtdose_sop_uids {
        let Some((study_uid, series_uid, sop_class_uid, _)) = lookup.get(sop_uid) else {
            continue;
        };
        match backend.get_instance_object_until(
            study_uid,
            series_uid,
            sop_uid,
            sop_class_uid,
            TAG_STOP_RTDOSE,
        ) {
            Ok(obj) => {
                let dose_comment = prim_str(&obj, TAG_DOSE_COMMENT);
                let dose_type = prim_str(&obj, TAG_DOSE_TYPE);
                let dose_summation_type = prim_str(&obj, TAG_DOSE_SUMMATION_TYPE);
                let referenced_plan_uid = first_ref_sop_uid(&obj, TAG_REF_RT_PLAN_SEQ);
                // Prefer the top-level Referenced Structure Set Sequence; fall back to a
                // structure-set reference nested in the Plan Overview Sequence (newer
                // composite doses carry the link there).
                let referenced_rtstruct_uid = first_ref_sop_uid(&obj, TAG_REF_STRUCT_SET_SEQ)
                    .or_else(|| plan_overview_ref_rtstruct_uid(&obj));

                let dose = RtDoseInfo {
                    sop_uid: sop_uid.clone(),
                    study_uid: study_uid.clone(),
                    series_uid: series_uid.clone(),
                    sop_class_uid: sop_class_uid.clone(),
                    dose_comment,
                    dose_type,
                    dose_summation_type,
                    referenced_plan_uid: referenced_plan_uid.clone(),
                    referenced_rtstruct_uid: referenced_rtstruct_uid.clone(),
                };

                // Try matching to an existing bundle: plan UID first, then RTSTRUCT UID.
                let matched = if let Some(plan_uid) = &referenced_plan_uid {
                    if let Some(bundle) = bundles
                        .iter_mut()
                        .find(|b| b.plan.as_ref().is_some_and(|p| &p.sop_uid == plan_uid))
                    {
                        bundle.doses.push(dose.clone());
                        bundle.label = compute_label(
                            bundle.plan.as_ref(),
                            &bundle.doses,
                            bundle.structure_set.as_ref(),
                        );
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                if !matched {
                    let matched_by_ss = if let Some(ss_uid) = &referenced_rtstruct_uid {
                        if let Some(bundle) = bundles.iter_mut().find(|b| {
                            b.structure_set
                                .as_ref()
                                .is_some_and(|s| &s.sop_uid == ss_uid)
                        }) {
                            bundle.doses.push(dose.clone());
                            bundle.label = compute_label(
                                bundle.plan.as_ref(),
                                &bundle.doses,
                                bundle.structure_set.as_ref(),
                            );
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };

                    if !matched_by_ss {
                        // Orphan dose — create a standalone bundle.
                        // If it references a RTSTRUCT present in the lookup, fetch it.
                        let ss_info = referenced_rtstruct_uid
                            .as_deref()
                            .filter(|uid| lookup.contains_key(*uid))
                            .and_then(|uid| {
                                rtstruct_infos
                                    .get(uid)
                                    .cloned()
                                    .or_else(|| fetch_rtstruct(backend.as_ref(), uid, &lookup))
                            });
                        let label =
                            compute_label(None, std::slice::from_ref(&dose), ss_info.as_ref());
                        bundles.push(RtBundle {
                            label,
                            plan: None,
                            structure_set: ss_info,
                            doses: vec![dose],
                        });
                    }
                }
            }
            Err(e) => {
                error!("[rt_bundle_worker] get_instance_object_until RTDOSE {sop_uid} failed: {e}");
            }
        }
    }

    let _ = tx.send(TaskResult::RtBundlesPhase2 { bundles });
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    fn ref_ss_item(inst_uid: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_SOP_INSTANCE_UID,
            VR::UI,
            inst_uid,
        )])
    }

    /// Wrap a root `InMemDicomObject` in the minimal file meta needed for a
    /// `DefaultDicomObject`.
    fn with_meta(inner: InMemDicomObject) -> DefaultDicomObject {
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.481.2") // RT Dose
            .media_storage_sop_instance_uid("1.0.dose")
            .transfer_syntax("1.2.840.10008.1.2.1")
            .build()
            .unwrap();
        inner.with_exact_meta(meta)
    }

    /// A Plan Overview Sequence item carrying a nested Referenced Structure Set
    /// Sequence yields its Referenced SOP Instance UID.
    #[test]
    fn plan_overview_yields_nested_rtstruct_uid() {
        let po_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_STRUCT_SET_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![ref_ss_item("1.2.3.rtstruct")])),
        )]);
        let root = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_PLAN_OVERVIEW_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![po_item])),
        )]);
        let obj = with_meta(root);

        assert_eq!(
            plan_overview_ref_rtstruct_uid(&obj).as_deref(),
            Some("1.2.3.rtstruct")
        );
    }

    /// No Plan Overview Sequence (or no nested reference) yields `None`.
    #[test]
    fn plan_overview_absent_yields_none() {
        let obj = with_meta(InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_DOSE_TYPE,
            VR::CS,
            "PHYSICAL",
        )]));
        assert_eq!(plan_overview_ref_rtstruct_uid(&obj), None);
    }
}
