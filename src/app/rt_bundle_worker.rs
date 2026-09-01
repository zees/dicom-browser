use log::{error, warn};
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::DefaultDicomObject;

use crate::backend::{DicomBackend, RetrieveRef, Series, is_rtdose, is_rtplan, is_rtstruct};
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
const TAG_REF_FRACTION_GROUP_SEQ: Tag = Tag(0x300C, 0x0022); // nested in (300C,0002)
const TAG_REF_BEAM_SEQ: Tag = Tag(0x300C, 0x0004); // nested in (300C,0022)
const TAG_REF_BEAM_NUMBER: Tag = Tag(0x300C, 0x0006);
const TAG_FRAME_OF_REFERENCE: Tag = Tag(0x0020, 0x0052);
// RTDOSE grid geometry (all read by the partial read — they sort before the
// stop tag (300C,0117)):
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_GRID_FRAME_OFFSET_VEC: Tag = Tag(0x3004, 0x000C);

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

/// Referenced Beam Number for a BEAM dose: ReferencedRTPlanSequence (300C,0002)
/// → ReferencedFractionGroupSequence (300C,0022) → ReferencedBeamSequence
/// (300C,0004) → Referenced Beam Number (300C,0006). Returns the first number
/// found; `None` when any level is absent (lenient — plenty of doses omit it).
fn referenced_beam_number(obj: &DefaultDicomObject) -> Option<i32> {
    let elem = obj.element(TAG_REF_RT_PLAN_SEQ).ok()?;
    let DicomValue::Sequence(plan_seq) = elem.value() else {
        return None;
    };
    for plan_item in plan_seq.items() {
        let Ok(fg_elem) = plan_item.element(TAG_REF_FRACTION_GROUP_SEQ) else {
            continue;
        };
        let DicomValue::Sequence(fg_seq) = fg_elem.value() else {
            continue;
        };
        for fg_item in fg_seq.items() {
            let Ok(beam_elem) = fg_item.element(TAG_REF_BEAM_SEQ) else {
                continue;
            };
            let DicomValue::Sequence(beam_seq) = beam_elem.value() else {
                continue;
            };
            for beam_item in beam_seq.items() {
                if let Ok(e) = beam_item.element(TAG_REF_BEAM_NUMBER)
                    && let DicomValue::Primitive(pv) = e.value()
                    && let Ok(n) = pv.to_str().trim().parse::<i32>()
                {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Parse a multi-valued numeric attribute (DS/IS list) into floats. Values may
/// arrive pre-split by the parser or as one backslash-joined string.
fn float_list(obj: &DefaultDicomObject, tag: Tag) -> Option<Vec<f32>> {
    let values: Vec<f32> = obj
        .element(tag)
        .ok()?
        .strings()
        .ok()?
        .iter()
        .flat_map(|s| s.split('\\'))
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

fn usize_at(obj: &DefaultDicomObject, tag: Tag) -> Option<usize> {
    obj.element(tag)
        .ok()
        .and_then(|e| e.to_int::<u32>().ok())
        .map(|v| v as usize)
}

/// Patient-space AABB of an RTDOSE grid, computed from header geometry only
/// (no pixel data needed). The box spans the oriented voxel grid padded by
/// half a spacing on every side. `None` when the geometry is missing or
/// degenerate — callers treat that as "extent unknown".
fn dose_extent_mm(obj: &DefaultDicomObject) -> Option<([f32; 3], [f32; 3])> {
    let ipp = float_list(obj, TAG_IMAGE_POSITION).filter(|v| v.len() >= 3)?;
    let spacing = float_list(obj, TAG_PIXEL_SPACING).filter(|v| v.len() >= 2)?;
    let (row_sp, col_sp) = (spacing[0], spacing[1]);
    let rows = usize_at(obj, TAG_ROWS)?;
    let cols = usize_at(obj, TAG_COLS)?;
    if rows == 0 || cols == 0 || row_sp <= 0.0 || col_sp <= 0.0 {
        return None;
    }
    let nframes = usize_at(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1);

    // IOP: first triplet = direction of increasing column index, second =
    // increasing row index (same convention as the MPR viewer). Identity when
    // absent — RT doses are usually axis-aligned.
    let iop = float_list(obj, TAG_IMAGE_ORIENTATION)
        .filter(|v| v.len() >= 6)
        .unwrap_or_else(|| vec![1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let col_dir = [iop[0], iop[1], iop[2]];
    let row_dir = [iop[3], iop[4], iop[5]];
    let normal = [
        col_dir[1] * row_dir[2] - col_dir[2] * row_dir[1],
        col_dir[2] * row_dir[0] - col_dir[0] * row_dir[2],
        col_dir[0] * row_dir[1] - col_dir[1] * row_dir[0],
    ];

    // Per-frame offsets along the normal; a single frame defaults to [0].
    let offsets = float_list(obj, TAG_GRID_FRAME_OFFSET_VEC).unwrap_or_else(|| vec![0.0; nframes]);
    let (off_first, off_last) = (
        offsets.first().copied().unwrap_or(0.0),
        offsets.last().copied().unwrap_or(0.0),
    );
    let slice_sp = if offsets.len() >= 2 {
        ((offsets[1] - offsets[0]).abs()).max(f32::EPSILON)
    } else {
        1.0
    };

    // Voxel-centre parameter ranges padded by half a spacing on every side.
    let c_range = [-0.5, cols as f32 - 0.5];
    let r_range = [-0.5, rows as f32 - 0.5];
    let k_range = [
        off_first.min(off_last) - slice_sp / 2.0,
        off_first.max(off_last) + slice_sp / 2.0,
    ];

    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for &c in &c_range {
        for &r in &r_range {
            for &k in &k_range {
                for axis in 0..3 {
                    let p = ipp[axis]
                        + col_dir[axis] * c * col_sp
                        + row_dir[axis] * r * row_sp
                        + normal[axis] * k;
                    min[axis] = min[axis].min(p);
                    max[axis] = max[axis].max(p);
                }
            }
        }
    }
    if min.iter().any(|v| !v.is_finite()) || max.iter().any(|v| !v.is_finite()) {
        return None;
    }
    Some((min, max))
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

/// Turn SOP UIDs into a retrieval batch, dropping any the lookup cannot place.
/// The RT scan retrieves header-only slices of many objects, so batching lets
/// the backend's concurrency policy apply instead of one association each
/// (plan-32 §4).
fn batch_items(sop_uids: &[String], lookup: &RtInstanceLookup) -> Vec<RetrieveRef> {
    sop_uids
        .iter()
        .filter_map(|sop_uid| {
            let (study_uid, series_uid, sop_class_uid, _) = lookup.get(sop_uid)?;
            Some(RetrieveRef::new(
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
            ))
        })
        .collect()
}

/// Extract the bundle-level RTSTRUCT metadata from a (header-only) object.
/// Shared by the batch path and the lazy single-object fallbacks below.
fn rtstruct_info(item: &RetrieveRef, obj: &DefaultDicomObject) -> RtStructInfo {
    RtStructInfo {
        sop_uid: item.sop_uid.clone(),
        study_uid: item.study_uid.clone(),
        series_uid: item.series_uid.clone(),
        sop_class_uid: item.sop_class_uid.clone(),
        ss_label: prim_str(obj, TAG_STRUCT_SET_LABEL),
        ss_date: prim_str(obj, TAG_STRUCT_SET_DATE),
        ss_time: prim_str(obj, TAG_STRUCT_SET_TIME),
        num_rois: seq_len(obj, TAG_STRUCT_SET_ROI_SEQ),
    }
}

fn fetch_rtstruct(
    backend: &dyn DicomBackend,
    sop_uid: &str,
    lookup: &RtInstanceLookup,
) -> Option<RtStructInfo> {
    let (study_uid, series_uid, sop_class_uid, _) = lookup.get(sop_uid)?;
    let item = RetrieveRef::new(study_uid, series_uid, sop_uid, sop_class_uid);
    match backend.get_instance_object_until(
        study_uid,
        series_uid,
        sop_uid,
        sop_class_uid,
        TAG_STOP_RTSTRUCT,
    ) {
        Ok(obj) => Some(rtstruct_info(&item, &obj)),
        Err(e) => {
            error!("[rt_bundle_worker] get_instance_object_until RTSTRUCT {sop_uid} failed: {e}");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// `browser_id` identifies the browser tab that asked for these bundles; every
/// result carries it back so a late reply lands on the tab that started the
/// query rather than on whichever tab happens to be active when it arrives.
pub(super) fn run_rt_bundle_worker(
    backend: Arc<dyn DicomBackend>,
    browser_id: u64,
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
            browser_id,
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
    let rtplan_items = batch_items(&rtplan_sop_uids, &lookup);
    if let Err(e) = backend.get_instance_objects(&rtplan_items, Some(TAG_STOP_RTPLAN), &mut |out| {
        let sop_uid = &out.item.sop_uid;
        match out.object {
            Ok(obj) => {
                let plan_label = prim_str(&obj, TAG_RT_PLAN_LABEL);
                let plan_name = prim_str(&obj, TAG_RT_PLAN_NAME);
                let plan_date = prim_str(&obj, TAG_RT_PLAN_DATE);
                let plan_time = prim_str(&obj, TAG_RT_PLAN_TIME);
                let num_beams = seq_len(&obj, TAG_BEAM_SEQ);
                let referenced_rtstruct_uid = first_ref_sop_uid(&obj, TAG_REF_STRUCT_SET_SEQ);
                rt_plan_infos.push(RtPlanInfo {
                    sop_uid: sop_uid.clone(),
                    study_uid: out.item.study_uid.clone(),
                    series_uid: out.item.series_uid.clone(),
                    sop_class_uid: out.item.sop_class_uid.clone(),
                    plan_label,
                    plan_name,
                    plan_date,
                    plan_time,
                    num_beams,
                    referenced_rtstruct_uid,
                });
            }
            Err(e) => {
                error!("[rt_bundle_worker] retrieve RTPLAN {sop_uid} failed: {e}");
            }
        }
    }) {
        error!("[rt_bundle_worker] RTPLAN batch failed: {e}");
    }
    // Results arrive in completion order; restore the caller's order so the
    // bundle list does not reshuffle between loads.
    rt_plan_infos.sort_by(|a, b| {
        let key = |p: &RtPlanInfo| rtplan_sop_uids.iter().position(|u| *u == p.sop_uid);
        key(a).cmp(&key(b))
    });

    // Retrieve RTSTRUCT objects that are referenced by at least one plan (and present in lookup).
    let mut rtstruct_infos: HashMap<String, RtStructInfo> = HashMap::new();
    let referenced_ss_uids: Vec<String> = rt_plan_infos
        .iter()
        .filter_map(|p| p.referenced_rtstruct_uid.as_deref())
        .filter(|uid| lookup.contains_key(*uid))
        .map(|uid| uid.to_owned())
        .collect();

    // Two plans may reference the same RTSTRUCT, so de-duplicate before the
    // batch rather than skipping inside it.
    let pending_ss_uids: Vec<String> = referenced_ss_uids
        .iter()
        .filter(|uid| !rtstruct_infos.contains_key(uid.as_str()))
        .cloned()
        .collect();
    let ss_items = batch_items(&pending_ss_uids, &lookup);
    if let Err(e) = backend.get_instance_objects(&ss_items, Some(TAG_STOP_RTSTRUCT), &mut |out| {
        match out.object {
            Ok(obj) => {
                rtstruct_infos.insert(out.item.sop_uid.clone(), rtstruct_info(out.item, &obj));
            }
            Err(e) => error!(
                "[rt_bundle_worker] retrieve RTSTRUCT {} failed: {e}",
                out.item.sop_uid
            ),
        }
    }) {
        error!("[rt_bundle_worker] RTSTRUCT batch failed: {e}");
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
        browser_id,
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

    // Retrieve every dose header in one batch, then process them in the
    // original order: bundle assembly below appends doses to bundles, so the
    // completion order the batch delivers must not leak into the result.
    let dose_items = batch_items(&rtdose_sop_uids, &lookup);
    let mut dose_objs: HashMap<String, DefaultDicomObject> = HashMap::new();
    if let Err(e) = backend.get_instance_objects(&dose_items, Some(TAG_STOP_RTDOSE), &mut |out| {
        match out.object {
            Ok(obj) => {
                dose_objs.insert(out.item.sop_uid.clone(), obj);
            }
            Err(e) => error!(
                "[rt_bundle_worker] retrieve RTDOSE {} failed: {e}",
                out.item.sop_uid
            ),
        }
    }) {
        error!("[rt_bundle_worker] RTDOSE batch failed: {e}");
    }

    for sop_uid in &rtdose_sop_uids {
        let Some((study_uid, series_uid, sop_class_uid, _)) = lookup.get(sop_uid) else {
            continue;
        };
        let Some(obj) = dose_objs.get(sop_uid) else {
            continue;
        };
        {
            {
                let dose_comment = prim_str(obj, TAG_DOSE_COMMENT);
                let dose_type = prim_str(obj, TAG_DOSE_TYPE);
                let dose_summation_type = prim_str(obj, TAG_DOSE_SUMMATION_TYPE);
                let referenced_plan_uid = first_ref_sop_uid(obj, TAG_REF_RT_PLAN_SEQ);
                // Prefer the top-level Referenced Structure Set Sequence; fall back to a
                // structure-set reference nested in the Plan Overview Sequence (newer
                // composite doses carry the link there).
                let referenced_rtstruct_uid = first_ref_sop_uid(obj, TAG_REF_STRUCT_SET_SEQ)
                    .or_else(|| plan_overview_ref_rtstruct_uid(obj));
                let beam_number = referenced_beam_number(obj);
                let frame_of_reference_uid = prim_str(obj, TAG_FRAME_OF_REFERENCE);
                let extent_mm = dose_extent_mm(obj);
                if extent_mm.is_none() {
                    warn!("[rt_bundle_worker] RTDOSE {sop_uid}: grid extent unknown");
                }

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
                    referenced_beam_number: beam_number,
                    frame_of_reference_uid,
                    extent_mm,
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
        }
    }

    let _ = tx.send(TaskResult::RtBundlesPhase2 {
        browser_id,
        bundles,
    });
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

    /// Nested ReferencedFractionGroup → ReferencedBeam → Referenced Beam Number
    /// is found through all three sequence levels.
    #[test]
    fn referenced_beam_number_found_through_nesting() {
        let beam_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_BEAM_NUMBER,
            VR::IS,
            "3",
        )]);
        let fg_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_BEAM_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![beam_item])),
        )]);
        let plan_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_FRACTION_GROUP_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![fg_item])),
        )]);
        let root = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_RT_PLAN_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![plan_item])),
        )]);
        assert_eq!(referenced_beam_number(&with_meta(root)), Some(3));
    }

    /// A plan reference without the fraction-group nesting yields `None`.
    #[test]
    fn referenced_beam_number_absent_yields_none() {
        let plan_item = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_SOP_INSTANCE_UID,
            VR::UI,
            "1.2.3.plan",
        )]);
        let root = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_REF_RT_PLAN_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![plan_item])),
        )]);
        assert_eq!(referenced_beam_number(&with_meta(root)), None);
    }

    fn geometry_object(ipp: &str, iop: Option<&str>) -> DefaultDicomObject {
        let mut elems = vec![
            DataElement::new(TAG_IMAGE_POSITION, VR::DS, ipp),
            DataElement::new(TAG_ROWS, VR::US, dicom_core::PrimitiveValue::from(10_u16)),
            DataElement::new(TAG_COLS, VR::US, dicom_core::PrimitiveValue::from(20_u16)),
            DataElement::new(TAG_NUMBER_OF_FRAMES, VR::IS, "5"),
            DataElement::new(TAG_PIXEL_SPACING, VR::DS, "2\\1"),
            DataElement::new(TAG_GRID_FRAME_OFFSET_VEC, VR::DS, "0\\3\\6\\9\\12"),
        ];
        if let Some(iop) = iop {
            elems.push(DataElement::new(TAG_IMAGE_ORIENTATION, VR::DS, iop));
        }
        with_meta(InMemDicomObject::from_element_iter(elems))
    }

    /// Axis-aligned grid: extent spans the voxel grid padded by half a spacing.
    /// 20 cols × 1 mm, 10 rows × 2 mm, offsets 0..12 with 3 mm slices.
    #[test]
    fn dose_extent_axis_aligned() {
        let obj = geometry_object("100\\200\\300", Some("1\\0\\0\\0\\1\\0"));
        let (min, max) = dose_extent_mm(&obj).expect("extent");
        assert!((min[0] - 99.5).abs() < 1e-3 && (max[0] - 119.5).abs() < 1e-3);
        assert!((min[1] - 199.0).abs() < 1e-3 && (max[1] - 219.0).abs() < 1e-3);
        assert!((min[2] - 298.5).abs() < 1e-3 && (max[2] - 313.5).abs() < 1e-3);
    }

    /// Rows/columns swapped into Y/X by a rotated IOP still produce a valid box.
    #[test]
    fn dose_extent_rotated_iop() {
        let obj = geometry_object("0\\0\\0", Some("0\\1\\0\\1\\0\\0"));
        let (min, max) = dose_extent_mm(&obj).expect("extent");
        // Columns (1 mm × 20) now run along Y; rows (2 mm × 10) along X.
        assert!((min[1] - -0.5).abs() < 1e-3 && (max[1] - 19.5).abs() < 1e-3);
        assert!((min[0] - -1.0).abs() < 1e-3 && (max[0] - 19.0).abs() < 1e-3);
    }

    /// Missing Image Position → extent unknown.
    #[test]
    fn dose_extent_missing_geometry_yields_none() {
        let obj = with_meta(InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_ROWS, VR::US, dicom_core::PrimitiveValue::from(10_u16)),
            DataElement::new(TAG_COLS, VR::US, dicom_core::PrimitiveValue::from(20_u16)),
        ]));
        assert_eq!(dose_extent_mm(&obj), None);
    }
}
