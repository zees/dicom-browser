// ---------------------------------------------------------------------------
// Key Object Selection (KOS / modality "KO") → MPR viewer.
//
// A KOS is a container that curates references to other SOP instances — images,
// SEG, and RT objects. `load_kos_into_mpr` resolves those references and
// composites them into a *single* MPR tab:
//   * the referenced image series becomes the background volume,
//   * referenced SEG segments and RTSTRUCT contours overlay as 3D structures,
//   * referenced RTDOSE instances overlay as dose washes.
//
// REG references are ignored for now (we do not yet apply spatial registration
// in the MPR viewer); RTPLAN/RTIMAGE are out of scope.
//
// Reference hierarchy is read primarily from CurrentRequestedProcedureEvidence-
// Sequence (0040,A375), which carries full Study/Series/SOP context inside the
// KOS object. A minimal KOS lacking that sequence falls back to the SR content
// tree (0040,A730 → ReferencedSOPSequence), whose SOP UIDs are then resolved to
// Study/Series via the local reference index.
//
// A KOS may reference *other* KOS instances, so not everything referenced is
// directly loadable — nested KOS documents are expanded transitively (with a
// cycle guard) down to their concrete image / SEG / RT leaves.
// ---------------------------------------------------------------------------

use crate::app::types::TabId;
use log::{debug, warn};
use std::sync::{Arc, mpsc};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};

use crate::backend::references::ReferenceQueryable;
use crate::backend::{DicomBackend, RetrieveRef};
use crate::model::{Structure3D, StructureSource};

use super::dose_worker::{load_dose_as_primary, load_dose_overlay};
use super::for_graph::{ForGraph, RegItem, parse_registration_items};
use crate::model::matrix4::identity4;
use super::reg_worker::build_series_volume;
use super::rtstruct_worker::{
    ReferenceOrigin, ReferencedImage, decode_reference_images, materialize_structures,
    parse_rtstruct,
};
use super::seg_worker::{
    is_image_sop_class, load_source_volume, materialize_segments, parse_seg_instance,
    synthesize_empty_volume,
};
use super::types::{BaseImageSetMsg, TaskResult};

// ── DICOM tags ────────────────────────────────────────────────────────────────
const TAG_EVIDENCE_SEQ: Tag = Tag(0x0040, 0xA375); // CurrentRequestedProcedureEvidenceSequence
const TAG_CONTENT_SEQ: Tag = Tag(0x0040, 0xA730); // ContentSequence (recursive)
const TAG_REF_SERIES_SEQ: Tag = Tag(0x0008, 0x1115); // ReferencedSeriesSequence
const TAG_REF_SOP_SEQ: Tag = Tag(0x0008, 0x1199); // ReferencedSOPSequence
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_REF_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REF_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);

// ── SOP Class UIDs used for classification ─────────────────────────────────────
const SOP_SEG: &str = "1.2.840.10008.5.1.4.1.1.66.4";
const SOP_RTSTRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";
const SOP_RTDOSE: &str = "1.2.840.10008.5.1.4.1.1.481.2";
const SOP_REG_SPATIAL: &str = "1.2.840.10008.5.1.4.1.1.66.1";
const SOP_REG_DEFORMABLE: &str = "1.2.840.10008.5.1.4.1.1.66.3";
const SOP_KOS: &str = "1.2.840.10008.5.1.4.1.1.88.59"; // Key Object Selection Document

/// One SOP instance referenced by the KOS, with as much hierarchy context as we
/// could resolve. `study_uid`/`series_uid` may be empty when only the content
/// tree was available and the local index could not resolve them.
#[derive(Clone)]
struct KosRef {
    sop_uid: String,
    sop_class_uid: String,
    study_uid: String,
    series_uid: String,
}

enum RefKind {
    Image,
    Seg,
    RtStruct,
    RtDose,
    /// Spatial Registration — used to place image sets relative to the overlays,
    /// not rendered directly.
    Reg,
    Skip,
}

fn classify(sop_class_uid: &str) -> RefKind {
    match sop_class_uid {
        SOP_SEG => RefKind::Seg,
        SOP_RTSTRUCT => RefKind::RtStruct,
        SOP_RTDOSE => RefKind::RtDose,
        SOP_REG_SPATIAL => RefKind::Reg,
        // Deformable registration cannot be expressed as a single 4×4 matrix — skip.
        SOP_REG_DEFORMABLE => RefKind::Skip,
        // A nested KOS is expanded during reference collection, never loaded
        // directly; guard here too since `is_image_sop_class` would otherwise
        // treat the KOS storage class as an image.
        SOP_KOS => RefKind::Skip,
        other if is_image_sop_class(other) => RefKind::Image,
        _ => RefKind::Skip,
    }
}

// ── Public entry point ─────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(super) fn load_kos_into_mpr(
    backend: Arc<dyn DicomBackend>,
    reference_backend: Option<Arc<dyn ReferenceQueryable>>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    // ── 1. Retrieve the KOS object ─────────────────────────────────────────
    let kos_obj =
        match backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid) {
            Ok(o) => o,
            Err(e) => {
                fail(&tx, &ctx, tab_id, format!("Could not retrieve KOS: {e}"));
                return;
            }
        };

    // ── 2. Extract & classify the referenced instances ─────────────────────
    // Nested KOS references are expanded transitively down to their leaves.
    let refs = collect_references(
        &backend,
        reference_backend.as_deref(),
        &kos_obj,
        &sop_uid,
        &study_uid,
    );
    if refs.is_empty() {
        fail(
            &tx,
            &ctx,
            tab_id,
            "KOS contains no resolvable references.".to_owned(),
        );
        return;
    }

    let mut images: Vec<ReferencedImage> = Vec::new();
    let mut seg_refs: Vec<KosRef> = Vec::new();
    let mut struct_refs: Vec<KosRef> = Vec::new();
    let mut dose_refs: Vec<KosRef> = Vec::new();
    let mut reg_refs: Vec<KosRef> = Vec::new();
    for r in refs {
        match classify(&r.sop_class_uid) {
            RefKind::Image => {
                // decode_reference_images requires a series UID; skip images we
                // couldn't resolve one for.
                if r.series_uid.is_empty() {
                    warn!("KOS: skipping image {} without a series UID", r.sop_uid);
                    continue;
                }
                images.push(ReferencedImage {
                    sop_instance_uid: r.sop_uid,
                    sop_class_uid: r.sop_class_uid,
                    study_instance_uid: r.study_uid,
                    series_instance_uid: r.series_uid,
                });
            }
            RefKind::Seg => seg_refs.push(r),
            RefKind::RtStruct => struct_refs.push(r),
            RefKind::RtDose => dose_refs.push(r),
            RefKind::Reg => reg_refs.push(r),
            RefKind::Skip => debug!(
                "KOS: ignoring reference {} ({})",
                r.sop_uid, r.sop_class_uid
            ),
        }
    }

    // ── 3. Fetch & parse the SEG / RTSTRUCT objects up-front ───────────────
    // (needed both to decode structures and, in the fallback, to resolve a
    // background volume from their own referenced images.)
    let seg_parsed: Vec<super::seg_worker::ParsedSegInstance> =
        fetch_objects(&backend, &seg_refs, &study_uid)
            .into_iter()
            .filter_map(|obj| match parse_seg_instance(&obj) {
                Ok(p) => Some(p),
                Err(e) => {
                    warn!("KOS: skipping SEG: {e}");
                    None
                }
            })
            .collect();

    let struct_parsed: Vec<super::rtstruct_worker::ParsedRtStruct> =
        fetch_objects(&backend, &struct_refs, &study_uid)
            .into_iter()
            .map(|obj| parse_rtstruct(&obj))
            .collect();

    // ── 4. Group images by series & pick the canvas (overlay-frame) set ─────
    // A KOS can reference several image sets in different frames of reference;
    // the canvas is the one the overlays were defined on (an RTSTRUCT/SEG source
    // series), else the set with the most images. Only its images become the
    // background volume; the others are offered as swappable alternates.
    let image_groups = group_images_by_series(&images);
    let ref_group_idx = choose_reference_group(&image_groups, &struct_parsed, &seg_parsed);
    let reference_images: Vec<ReferencedImage> = ref_group_idx
        .map(|i| image_groups[i].refs.clone())
        .unwrap_or_default();

    // ── 5. Build the background (canvas) volume ────────────────────────────
    let background = build_background(
        &backend,
        &study_uid,
        &ReferenceOrigin::new("KO", "", &sop_uid),
        &reference_images,
        &struct_parsed,
        &seg_parsed,
        &dose_refs,
        tab_id,
        &tx,
        &ctx,
    );
    let Some(bg) = background else {
        // build_background already reported the error.
        return;
    };

    // ── 6. Materialize overlaid structures (SEG + RTSTRUCT) ─────────────────
    // Each parsed object stamps its structures with a source descriptor so the
    // ROI table can group them per origin. Grouping keys: SEG series UID (so
    // several instances of one SEG series merge), RTSTRUCT SOP UID (each
    // structure set is its own group). A synthetic per-loop key stands in for
    // an unresolved UID so distinct sources never accidentally merge.
    let mut structures: Vec<Structure3D> = Vec::new();
    for (i, parsed) in seg_parsed.into_iter().enumerate() {
        let source = StructureSource {
            modality: "SEG".to_owned(),
            label: parsed.series_description.clone(),
            key: if parsed.series_uid.is_empty() {
                format!("seg-{i}")
            } else {
                parsed.series_uid.clone()
            },
        };
        structures.extend(materialize_segments(parsed.segments, bg.origin_mm, &source));
    }
    for (i, parsed) in struct_parsed.into_iter().enumerate() {
        let source = StructureSource {
            modality: "RTSTRUCT".to_owned(),
            label: parsed.ss_label.clone(),
            key: if parsed.sop_uid.is_empty() {
                format!("rtstruct-{i}")
            } else {
                parsed.sop_uid.clone()
            },
        };
        structures.extend(materialize_structures(
            parsed.structures,
            &bg.ref_image_geometry,
            bg.origin_mm,
            &source,
        ));
    }
    if !structures.is_empty() {
        // Empty label: keep the "KOS" tab label set when the tab was opened.
        let _ = tx.send(TaskResult::Structures3DReady {
            tab_id,
            structures,
            label: String::new(),
        });
    }

    // ── 7. Finalize the streamed volume (if any) ───────────────────────────
    if bg.streamed {
        let _ = tx.send(TaskResult::SeriesViewerTotal {
            tab_id,
            total: bg.total_frames,
        });
        let _ = tx.send(TaskResult::SeriesViewerDone { tab_id });
    }

    // ── 8. Dose overlays ───────────────────────────────────────────────────
    // Skip the dose already consumed as the primary volume, if any.
    for r in &dose_refs {
        if bg.primary_dose_sop.as_deref() == Some(r.sop_uid.as_str()) {
            continue;
        }
        let ru = ref_uids(r, &study_uid);
        load_dose_overlay(
            Arc::clone(&backend),
            ru.0,
            ru.1,
            ru.2,
            ru.3,
            tab_id,
            tx.clone(),
            ctx.clone(),
        );
    }

    // ── 9. Alternate background image sets (registration swap) ─────────────
    // Build the other referenced image series as swappable bases, placed under
    // the fixed overlays via the referenced REG objects. Done last: the canvas
    // is already on screen, so this progressively enriches the tab.
    if let Some(ri) = ref_group_idx
        && image_groups.len() > 1
    {
        let alt = build_alt_bases(
            &backend,
            &study_uid,
            &image_groups,
            ri,
            bg.reference_for_uid.as_deref(),
            &reg_refs,
        );
        if !alt.is_empty() {
            let _ = tx.send(TaskResult::BaseImageSetsReady { tab_id, sets: alt });
        }
    }

    ctx.request_repaint();
}

// ── Background volume resolution ────────────────────────────────────────────────

struct Background {
    /// Grid origin (patient mm) that structures are shifted relative to.
    origin_mm: [f32; 3],
    /// Per-referenced-image sampling geometry (only populated for the streamed
    /// image path; empty otherwise — RTSTRUCT contours then fall back to their
    /// own SourcePixelPlanes geometry).
    ref_image_geometry: std::collections::HashMap<String, crate::model::SamplingGeometry>,
    /// True when the volume was streamed as frames (needs SeriesViewerTotal/Done
    /// to finalize); false when emitted in-memory via MprVolumeReady.
    streamed: bool,
    total_frames: usize,
    /// SOP UID of a dose instance already loaded as the primary volume, so the
    /// dose-overlay pass skips it.
    primary_dose_sop: Option<String>,
    /// Frame of Reference UID of the canvas volume, used to place alternate image
    /// sets relative to it. `None` when unknown (e.g. synthesized fallback).
    reference_for_uid: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn build_background(
    backend: &Arc<dyn DicomBackend>,
    kos_study_uid: &str,
    kos_origin: &ReferenceOrigin,
    images: &[ReferencedImage],
    struct_parsed: &[super::rtstruct_worker::ParsedRtStruct],
    seg_parsed: &[super::seg_worker::ParsedSegInstance],
    dose_refs: &[KosRef],
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Option<Background> {
    let empty_geom = std::collections::HashMap::new();

    // (a) KOS references images directly — the common case.
    if !images.is_empty() {
        let decoded =
            decode_reference_images(backend, images, kos_study_uid, kos_origin, tab_id, tx, ctx)?;
        return Some(Background {
            origin_mm: decoded.origin_mm,
            ref_image_geometry: decoded.ref_image_geometry,
            streamed: true,
            total_frames: decoded.total_frames,
            primary_dose_sop: None,
            reference_for_uid: decoded.frame_of_reference_uid,
        });
    }

    // (b) No images, but an RTSTRUCT references its own image set.
    if let Some(parsed) = struct_parsed
        .iter()
        .find(|p| !p.referenced_images.is_empty())
    {
        // The references now come from the RTSTRUCT, not the KOS — report failures
        // against the object that actually carries them.
        let origin = ReferenceOrigin::new("RTSTRUCT", &parsed.ss_label, &parsed.sop_uid);
        let decoded = decode_reference_images(
            backend,
            &parsed.referenced_images,
            kos_study_uid,
            &origin,
            tab_id,
            tx,
            ctx,
        )?;
        return Some(Background {
            origin_mm: decoded.origin_mm,
            ref_image_geometry: decoded.ref_image_geometry,
            streamed: true,
            total_frames: decoded.total_frames,
            primary_dose_sop: None,
            reference_for_uid: decoded.frame_of_reference_uid,
        });
    }

    // (c) No images, but a SEG carries its own source-image references, or (as a
    //     last resort) its self-contained geometry to synthesize an empty volume.
    if !seg_parsed.is_empty() {
        for parsed in seg_parsed {
            if let Some((origin, volume, window)) =
                load_source_volume(backend, kos_study_uid, &parsed.source_series_uids)
            {
                let (wc, ww) = window.unwrap_or((40.0, 400.0));
                let _ = tx.send(TaskResult::SeriesViewerWl { tab_id, wc, ww });
                let _ = tx.send(TaskResult::MprVolumeReady { tab_id, volume });
                return Some(Background {
                    origin_mm: origin,
                    ref_image_geometry: empty_geom,
                    streamed: false,
                    total_frames: 0,
                    primary_dose_sop: None,
                    reference_for_uid: None,
                });
            }
        }
        // Synthesize an empty volume spanning every segment's extent.
        let all_segments: Vec<_> = seg_parsed
            .iter()
            .flat_map(|p| p.segments.iter().cloned())
            .collect();
        if !all_segments.is_empty() {
            let volume = synthesize_empty_volume(&all_segments);
            let origin = volume.origin;
            let _ = tx.send(TaskResult::MprVolumeReady { tab_id, volume });
            return Some(Background {
                origin_mm: origin,
                ref_image_geometry: empty_geom,
                streamed: false,
                total_frames: 0,
                primary_dose_sop: None,
                reference_for_uid: None,
            });
        }
    }

    // (d) Dose-only KOS: load the first dose as the primary volume.
    if let Some(first) = dose_refs.first() {
        let ru = ref_uids(first, kos_study_uid);
        load_dose_as_primary(
            Arc::clone(backend),
            ru.0,
            ru.1,
            ru.2,
            ru.3,
            tab_id,
            tx.clone(),
            ctx.clone(),
        );
        return Some(Background {
            origin_mm: [0.0, 0.0, 0.0],
            ref_image_geometry: empty_geom,
            streamed: false,
            total_frames: 0,
            primary_dose_sop: Some(first.sop_uid.clone()),
            reference_for_uid: None,
        });
    }

    fail(
        tx,
        ctx,
        tab_id,
        "KOS references no viewable image, segmentation, structure set, or dose.".to_owned(),
    );
    None
}

// ── Alternate image sets (registration swap) ────────────────────────────────────

/// Referenced image instances grouped by their series.
struct ImageGroup {
    study_uid: String,
    series_uid: String,
    refs: Vec<ReferencedImage>,
}

/// Group referenced images by SeriesInstanceUID, preserving first-seen order.
fn group_images_by_series(images: &[ReferencedImage]) -> Vec<ImageGroup> {
    let mut groups: Vec<ImageGroup> = Vec::new();
    for img in images {
        if let Some(g) = groups
            .iter_mut()
            .find(|g| g.series_uid == img.series_instance_uid)
        {
            g.refs.push(img.clone());
        } else {
            groups.push(ImageGroup {
                study_uid: img.study_instance_uid.clone(),
                series_uid: img.series_instance_uid.clone(),
                refs: vec![img.clone()],
            });
        }
    }
    groups
}

/// Choose the canvas image set: the group the overlays were defined on (a series
/// referenced by an RTSTRUCT or a SEG source), else the group with the most
/// images. Returns `None` when there are no image groups.
fn choose_reference_group(
    groups: &[ImageGroup],
    struct_parsed: &[super::rtstruct_worker::ParsedRtStruct],
    seg_parsed: &[super::seg_worker::ParsedSegInstance],
) -> Option<usize> {
    if groups.is_empty() {
        return None;
    }
    let mut overlay_series: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for p in struct_parsed {
        for ri in &p.referenced_images {
            overlay_series.insert(ri.series_instance_uid.as_str());
        }
    }
    for p in seg_parsed {
        for s in &p.source_series_uids {
            overlay_series.insert(s.series_uid.as_str());
        }
    }
    if let Some(idx) = groups
        .iter()
        .position(|g| overlay_series.contains(g.series_uid.as_str()))
    {
        return Some(idx);
    }
    // Fall back to the group with the most images.
    groups
        .iter()
        .enumerate()
        .max_by_key(|(_, g)| g.refs.len())
        .map(|(i, _)| i)
}

/// Build the non-canvas image series into swappable base sets, each placed under
/// the fixed overlays via the registration graph. Sets whose frame of reference
/// has no path to the canvas are still returned but flagged `placeable = false`
/// (the selector greys them out).
fn build_alt_bases(
    backend: &Arc<dyn DicomBackend>,
    fallback_study_uid: &str,
    groups: &[ImageGroup],
    ref_idx: usize,
    ref_for_uid: Option<&str>,
    reg_refs: &[KosRef],
) -> Vec<BaseImageSetMsg> {
    // Parse all referenced REG objects into a frame-of-reference graph.
    let regs: Vec<Vec<RegItem>> = fetch_objects(backend, reg_refs, fallback_study_uid)
        .into_iter()
        .map(|obj| parse_registration_items(&obj))
        .filter(|items| !items.is_empty())
        .collect();
    let graph = ForGraph::from_regs(&regs);

    let mut out = Vec::new();
    for (i, g) in groups.iter().enumerate() {
        if i == ref_idx {
            continue;
        }
        let study = if g.study_uid.is_empty() {
            fallback_study_uid
        } else {
            g.study_uid.as_str()
        };
        let sv = match build_series_volume(Arc::clone(backend), study, &g.series_uid) {
            Ok(sv) => sv,
            Err(e) => {
                warn!("KOS: skipping alternate image set {}: {e}", g.series_uid);
                continue;
            }
        };

        // Reference-patient → this-set-patient transform (identity when the two
        // share a frame of reference; None when unreachable → not placeable).
        let (to_ref_inv, placeable) = match (ref_for_uid, sv.frame_of_reference_uid.as_deref()) {
            (Some(rf), Some(sf)) => match graph.transform_between(rf, sf) {
                Some(m) => (m, true),
                None => (identity4(), false),
            },
            _ => (identity4(), false),
        };

        let modality = sv
            .volume
            .modality
            .clone()
            .unwrap_or_else(|| "IMG".to_owned());
        let label = format!("{modality} ({} img)", sv.volume.n_slices());
        out.push(BaseImageSetMsg {
            label,
            study_uid: study.to_owned(),
            series_uid: g.series_uid.clone(),
            volume: sv.volume,
            iop: sv.iop,
            to_ref_inv,
            wc: sv.wc,
            ww: sv.ww,
            placeable,
        });
    }
    out
}

// ── Object retrieval helpers ────────────────────────────────────────────────────

/// (study, series, sop, class) tuple to feed the per-type loaders, falling back
/// to the KOS's own study UID when the reference didn't carry one.
fn ref_uids(r: &KosRef, fallback_study: &str) -> (String, String, String, String) {
    let study = if r.study_uid.is_empty() {
        fallback_study.to_owned()
    } else {
        r.study_uid.clone()
    };
    (
        study,
        r.series_uid.clone(),
        r.sop_uid.clone(),
        r.sop_class_uid.clone(),
    )
}

/// Retrieve every referenced object in one batch (plan-32 §4), so a KOS that
/// cites a dozen SEG/RTSTRUCT/REG objects pays the backend's parallel retrieval
/// rather than one association each. Objects come back in **reference order**
/// regardless of completion order; unavailable ones are logged and dropped,
/// exactly as the per-object path did.
fn fetch_objects(
    backend: &Arc<dyn DicomBackend>,
    refs: &[KosRef],
    fallback_study: &str,
) -> Vec<DefaultDicomObject> {
    let items: Vec<RetrieveRef> = refs
        .iter()
        .map(|r| {
            let (study, series, sop, class) = ref_uids(r, fallback_study);
            RetrieveRef::new(study, series, sop, class)
        })
        .collect();
    let mut slots: Vec<Option<DefaultDicomObject>> =
        std::iter::repeat_with(|| None).take(items.len()).collect();
    if let Err(e) = backend.get_instance_objects(&items, None, &mut |out| match out.object {
        Ok(obj) => slots[out.index] = Some(obj),
        Err(e) => warn!(
            "KOS: referenced instance {} unavailable: {e}",
            out.item.sop_uid
        ),
    }) {
        warn!("KOS: batch retrieval failed: {e}");
    }
    slots.into_iter().flatten().collect()
}

fn fail(tx: &mpsc::Sender<TaskResult>, ctx: &egui::Context, tab_id: TabId, error: String) {
    let _ = tx.send(TaskResult::SeriesViewerError { tab_id, error });
    ctx.request_repaint();
}

// ── Reference extraction ────────────────────────────────────────────────────────

/// Resolve every SOP instance the KOS transitively references, following nested
/// Key Object Selection documents — a KOS may reference other KOS instances, so
/// not everything referenced is directly loadable. Nested KOS documents are
/// expanded in place (their own references are collected) and are never returned
/// as loadable leaves. A visited set guards against reference cycles and
/// duplicate work; leaves are de-duplicated by SOP Instance UID.
fn collect_references(
    backend: &Arc<dyn DicomBackend>,
    ref_backend: Option<&dyn ReferenceQueryable>,
    root_obj: &DefaultDicomObject,
    root_sop_uid: &str,
    fallback_study_uid: &str,
) -> Vec<KosRef> {
    let mut result: Vec<KosRef> = Vec::new();
    let mut seen_sop: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut visited_kos: std::collections::HashSet<String> = std::collections::HashSet::new();
    visited_kos.insert(root_sop_uid.to_owned());

    // Nested KOS references still to be expanded.
    let mut pending: Vec<KosRef> = Vec::new();

    ingest(
        extract_references(root_obj, root_sop_uid, ref_backend),
        &mut result,
        &mut seen_sop,
        &mut visited_kos,
        &mut pending,
    );

    while let Some(kref) = pending.pop() {
        let (study, series, sop, class) = ref_uids(&kref, fallback_study_uid);
        if series.is_empty() {
            warn!("KOS: cannot expand nested KOS {sop} without a series UID");
            continue;
        }
        let nested = match backend.get_instance_object(&study, &series, &sop, &class) {
            Ok(o) => o,
            Err(e) => {
                warn!("KOS: nested KOS {sop} unavailable: {e}");
                continue;
            }
        };
        ingest(
            extract_references(&nested, &sop, ref_backend),
            &mut result,
            &mut seen_sop,
            &mut visited_kos,
            &mut pending,
        );
    }

    result
}

/// Sort a freshly-extracted batch of references: nested KOS documents go onto the
/// expansion queue (once each), everything else onto the de-duplicated result.
fn ingest(
    refs: Vec<KosRef>,
    result: &mut Vec<KosRef>,
    seen_sop: &mut std::collections::HashSet<String>,
    visited_kos: &mut std::collections::HashSet<String>,
    pending: &mut Vec<KosRef>,
) {
    for r in refs {
        if r.sop_class_uid == SOP_KOS {
            if visited_kos.insert(r.sop_uid.clone()) {
                pending.push(r);
            }
        } else if seen_sop.insert(r.sop_uid.clone()) {
            result.push(r);
        }
    }
}

/// Resolve a single object's referenced instances. Prefers the self-contained
/// hierarchy in CurrentRequestedProcedureEvidenceSequence (0040,A375); falls back
/// to the content-tree SOP references resolved against the local index.
fn extract_references(
    obj: &DefaultDicomObject,
    kos_sop_uid: &str,
    ref_backend: Option<&dyn ReferenceQueryable>,
) -> Vec<KosRef> {
    let mut refs = extract_evidence_refs(obj);
    if !refs.is_empty() {
        return refs;
    }

    // Fallback: content tree gives only SOP UID + class; resolve study/series
    // from the local index (drop references we can't resolve).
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
    // The KOS never references itself; guard against a degenerate self-loop.
    refs.retain(|r| r.sop_uid != kos_sop_uid);
    refs
}

/// Parse CurrentRequestedProcedureEvidenceSequence (0040,A375):
/// study → ReferencedSeriesSequence → series → ReferencedSOPSequence → SOP.
fn extract_evidence_refs(obj: &DefaultDicomObject) -> Vec<KosRef> {
    let mut out: Vec<KosRef> = Vec::new();
    let mut seen = std::collections::HashSet::new();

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
                out.push(KosRef {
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

/// Walk the SR ContentSequence (0040,A730) recursively, collecting the SOP
/// references in each item's ReferencedSOPSequence (0008,1199). Study/series
/// context is not present in the content tree and is left empty.
fn extract_content_refs(obj: &DefaultDicomObject) -> Vec<KosRef> {
    let mut out: Vec<KosRef> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    fn walk(
        items: &[InMemDicomObject],
        seen: &mut std::collections::HashSet<String>,
        out: &mut Vec<KosRef>,
    ) {
        for item in items {
            if let Some(sop_items) = sequence_items(item, TAG_REF_SOP_SEQ) {
                for sop_item in sop_items {
                    let sop_uid = prim_str(sop_item, TAG_REF_SOP_INSTANCE_UID);
                    if sop_uid.is_empty() || !seen.insert(sop_uid.clone()) {
                        continue;
                    }
                    out.push(KosRef {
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

    if let Some(root) = sequence_items(obj, TAG_CONTENT_SEQ) {
        walk(root, &mut seen, &mut out);
    }
    out
}

// ── Small DICOM accessors ───────────────────────────────────────────────────────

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
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};
    use dicom_object::FileMetaTableBuilder;

    const SOP_CT: &str = "1.2.840.10008.5.1.4.1.1.2";

    fn ui(tag: Tag, val: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, VR::UI, val)
    }

    fn seq(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        )
    }

    fn ref_sop(class_uid: &str, inst_uid: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            ui(TAG_REF_SOP_CLASS_UID, class_uid),
            ui(TAG_REF_SOP_INSTANCE_UID, inst_uid),
        ])
    }

    fn as_kos(inner: InMemDicomObject) -> DefaultDicomObject {
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(SOP_KOS)
            .media_storage_sop_instance_uid("1.0.ko")
            .transfer_syntax("1.2.840.10008.1.2.1")
            .build()
            .unwrap();
        inner.with_exact_meta(meta)
    }

    #[test]
    fn evidence_refs_carry_study_series_and_are_classified() {
        // A375: one study → one series → three referenced SOPs (image, RTSTRUCT, REG).
        let series_item = InMemDicomObject::from_element_iter(vec![
            ui(TAG_SERIES_INSTANCE_UID, "1.series.ct"),
            seq(
                TAG_REF_SOP_SEQ,
                vec![
                    ref_sop(SOP_CT, "1.img.1"),
                    ref_sop(SOP_RTSTRUCT, "1.rtss.1"),
                    ref_sop(SOP_REG_SPATIAL, "1.reg.1"),
                ],
            ),
        ]);
        let study_item = InMemDicomObject::from_element_iter(vec![
            ui(TAG_STUDY_INSTANCE_UID, "1.study"),
            seq(TAG_REF_SERIES_SEQ, vec![series_item]),
        ]);
        let obj = as_kos(InMemDicomObject::from_element_iter(vec![seq(
            TAG_EVIDENCE_SEQ,
            vec![study_item],
        )]));

        let refs = extract_references(&obj, "1.0.ko", None);
        assert_eq!(refs.len(), 3);

        let img = refs.iter().find(|r| r.sop_uid == "1.img.1").unwrap();
        assert_eq!(img.study_uid, "1.study");
        assert_eq!(img.series_uid, "1.series.ct");
        assert!(matches!(classify(&img.sop_class_uid), RefKind::Image));
        assert!(matches!(classify(SOP_RTSTRUCT), RefKind::RtStruct));
        // Spatial REG is used to place image sets; deformable REG is skipped.
        assert!(matches!(classify(SOP_REG_SPATIAL), RefKind::Reg));
        assert!(matches!(classify(SOP_REG_DEFORMABLE), RefKind::Skip));
    }

    #[test]
    fn content_tree_used_when_no_evidence_sequence() {
        // No A375; a single content item carries a ReferencedSOPSequence.
        let content_item = InMemDicomObject::from_element_iter(vec![seq(
            TAG_REF_SOP_SEQ,
            vec![ref_sop(SOP_CT, "1.img.2")],
        )]);
        let obj = as_kos(InMemDicomObject::from_element_iter(vec![seq(
            TAG_CONTENT_SEQ,
            vec![content_item],
        )]));

        // No reference backend: the ref is still found, study/series stay empty.
        let refs = extract_references(&obj, "1.0.ko", None);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].sop_uid, "1.img.2");
        assert!(refs[0].study_uid.is_empty());
        assert!(refs[0].series_uid.is_empty());
    }

    #[test]
    fn nested_kos_is_not_classified_as_image() {
        // Regression: the KOS storage class matches `is_image_sop_class`, so it
        // must be special-cased to Skip rather than decoded as an image.
        assert!(matches!(classify(SOP_KOS), RefKind::Skip));
    }

    #[test]
    fn ingest_queues_nested_kos_and_keeps_leaves() {
        let batch = vec![
            KosRef {
                sop_uid: "1.img".to_owned(),
                sop_class_uid: SOP_CT.to_owned(),
                study_uid: "1.st".to_owned(),
                series_uid: "1.se".to_owned(),
            },
            KosRef {
                sop_uid: "1.nested.ko".to_owned(),
                sop_class_uid: SOP_KOS.to_owned(),
                study_uid: "1.st".to_owned(),
                series_uid: "1.se.ko".to_owned(),
            },
        ];
        let mut result = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut visited = std::collections::HashSet::new();
        let mut pending = Vec::new();
        ingest(batch, &mut result, &mut seen, &mut visited, &mut pending);

        // The image is a loadable leaf; the nested KOS is queued for expansion.
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].sop_uid, "1.img");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].sop_uid, "1.nested.ko");
    }

    #[test]
    fn self_reference_is_dropped() {
        let content_item = InMemDicomObject::from_element_iter(vec![seq(
            TAG_REF_SOP_SEQ,
            vec![ref_sop(SOP_KOS, "1.0.ko")],
        )]);
        let obj = as_kos(InMemDicomObject::from_element_iter(vec![seq(
            TAG_CONTENT_SEQ,
            vec![content_item],
        )]));
        let refs = extract_references(&obj, "1.0.ko", None);
        assert!(refs.is_empty());
    }
}
