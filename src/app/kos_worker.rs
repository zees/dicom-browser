// ---------------------------------------------------------------------------
// Key Object Selection (KOS / modality "KO") → MPR viewer.
//
// A KOS is a container that curates references to other SOP instances — images,
// SEG, and RT objects. `load_kos_into_mpr` resolves those references and
// composites them into a *single* MPR tab:
//   * the referenced image series becomes the background volume,
//   * referenced SEG segments and RTSTRUCT contours overlay as 3D structures,
//   * referenced RTDOSE instances and dose Parametric Maps overlay as dose
//     washes,
//   * the other referenced image series become alternate backgrounds, placed
//     through the referenced Spatial Registrations.
//
// Everything is placed in the canvas's frame of reference (plan-73 §2): a SEG
// or dose in another frame is moved there through the referenced REGs, and
// one no registration reaches is not shown — never drawn in the wrong frame.
// RTPLAN/RTIMAGE are out of scope.
//
// `load_baseline_into_mpr` opens a dose-baseline RT bundle (plan-73 §7) from
// the same machinery: the canvas is the image set in the primary dose's frame
// of reference, the doses come from the bundle's dose selection, and the
// KOS's references to standard RT objects are ignored.
//
// The reference hierarchy is read by `kos_refs`. A KOS may reference *other*
// KOS instances, so not everything referenced is directly loadable — nested KOS
// documents are expanded transitively (with a cycle guard) down to their
// concrete image / SEG / RT leaves.
// ---------------------------------------------------------------------------

use crate::app::types::TabId;
use log::{debug, warn};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, mpsc};

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;

use crate::backend::references::ReferenceQueryable;
use crate::backend::{DicomBackend, RetrieveRef};
use crate::model::matrix4::identity4;
use crate::model::{
    DoseFrame, DosePlacement, KosRefInfo, RtDoseInfo, Structure3D, StructureSource,
};

use super::dose_worker::{
    DosePmRole, FirstImageGate, SOP_PARAMETRIC_MAP, dose_pm_role, load_dose_as_primary,
    load_dose_overlay, load_dose_selection, pm_volume_origin,
};
use super::for_graph::{ForGraph, RegItem, parse_registration_items};
use super::kos_refs::extract_references;
use super::reg_worker::build_series_volume;
use super::rtstruct_worker::{
    ReferenceOrigin, ReferencedImage, decode_reference_images, materialize_structures,
    parse_rtstruct,
};
use super::seg_worker::{
    is_image_sop_class, load_source_volume, materialize_segments_placed, parse_seg_instance,
    synthesize_empty_volume,
};
use super::types::{BaseImageSetMsg, TaskResult};

/// A reference as the KOS gives it.
type KosRef = KosRefInfo;

// ── SOP Class UIDs used for classification ─────────────────────────────────────
const SOP_SEG: &str = "1.2.840.10008.5.1.4.1.1.66.4";
const SOP_RTSTRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";
const SOP_RTDOSE: &str = "1.2.840.10008.5.1.4.1.1.481.2";
const SOP_REG_SPATIAL: &str = "1.2.840.10008.5.1.4.1.1.66.1";
const SOP_REG_DEFORMABLE: &str = "1.2.840.10008.5.1.4.1.1.66.3";
const SOP_KOS: &str = "1.2.840.10008.5.1.4.1.1.88.59"; // Key Object Selection Document

/// A Parametric Map's header: everything up to the functional groups, which
/// is all [`dose_pm_role`] and the volume origin need — never the pixels.
const TAG_STOP_PM_HEADER: Tag = Tag(0x5200, 0x9231);
/// An image's header up to and including its Frame of Reference UID.
const TAG_STOP_AFTER_FOR: Tag = Tag(0x0020, 0x0053);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);

enum RefKind {
    Image,
    Seg,
    RtStruct,
    RtDose,
    /// Spatial Registration — used to place image sets relative to the overlays,
    /// not rendered directly.
    Reg,
    /// A Parametric Map: a dose when its header says so (plan-73), never an
    /// image — routed after a header read.
    ParametricMap,
    Skip,
}

fn classify(sop_class_uid: &str) -> RefKind {
    match sop_class_uid {
        SOP_SEG => RefKind::Seg,
        SOP_RTSTRUCT => RefKind::RtStruct,
        SOP_RTDOSE => RefKind::RtDose,
        SOP_REG_SPATIAL => RefKind::Reg,
        SOP_PARAMETRIC_MAP => RefKind::ParametricMap,
        // Deformable registration cannot be expressed as a single 4×4 matrix — skip.
        SOP_REG_DEFORMABLE => RefKind::Skip,
        // A nested KOS is expanded during reference collection, never loaded
        // directly.
        SOP_KOS => RefKind::Skip,
        other if is_image_sop_class(other) => RefKind::Image,
        _ => RefKind::Skip,
    }
}

/// A dose to overlay, with its frame of reference when a header told it.
struct DoseRef {
    r: KosRef,
    /// Empty when not known before the dose is decoded (an RT Dose).
    for_uid: String,
    /// A Parametric Map's header, kept for the volume origin when the dose
    /// becomes the primary volume.
    header: Option<DefaultDicomObject>,
}

/// How a KOS is opened.
enum Mode {
    /// The generic KOS viewer: everything the KOS references.
    Viewer,
    /// A dose-baseline bundle (plan-73): `doses` is the bundle's list, the
    /// primary first, `initial` the one shown first. They load through the
    /// dose selection, not as overlays.
    Baseline {
        doses: Vec<RtDoseInfo>,
        initial: usize,
    },
}

// ── Public entry points ────────────────────────────────────────────────────────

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
    let kos = RetrieveRef::new(study_uid, series_uid, sop_uid, sop_class_uid);
    load(
        &backend,
        reference_backend.as_deref(),
        &kos,
        Mode::Viewer,
        tab_id,
        &tx,
        &ctx,
    );
    ctx.request_repaint();
}

/// Open a dose-baseline RT bundle (plan-73 §7): the KOS's image set in the
/// primary dose's frame of reference is the canvas (the dose itself when
/// there is none), its SEGs are placed on it through its REGs, and the
/// primary dose loads through the bundle's dose selection. Tells the tab how
/// to place the bundle's other doses (`DosePlacementReady`).
#[allow(clippy::too_many_arguments)]
pub(super) fn load_baseline_into_mpr(
    backend: Arc<dyn DicomBackend>,
    reference_backend: Option<Arc<dyn ReferenceQueryable>>,
    kos: RetrieveRef,
    doses: Vec<RtDoseInfo>,
    initial: usize,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    if doses.is_empty() {
        fail(&tx, &ctx, tab_id, "The baseline has no dose.".to_owned());
        return;
    }
    load(
        &backend,
        reference_backend.as_deref(),
        &kos,
        Mode::Baseline { doses, initial },
        tab_id,
        &tx,
        &ctx,
    );
    ctx.request_repaint();
}

fn load(
    backend: &Arc<dyn DicomBackend>,
    reference_backend: Option<&dyn ReferenceQueryable>,
    kos: &RetrieveRef,
    mode: Mode,
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) {
    let study_uid = kos.study_uid.as_str();
    let baseline = matches!(mode, Mode::Baseline { .. });

    // ── 1. Retrieve the KOS object ─────────────────────────────────────────
    let kos_obj = match backend.get_instance_object(
        &kos.study_uid,
        &kos.series_uid,
        &kos.sop_uid,
        &kos.sop_class_uid,
    ) {
        Ok(o) => o,
        Err(e) => {
            fail(tx, ctx, tab_id, format!("Could not retrieve KOS: {e}"));
            return;
        }
    };

    // ── 2. Extract & classify the referenced instances ─────────────────────
    // Nested KOS references are expanded transitively down to their leaves.
    let refs = collect_references(
        backend,
        reference_backend,
        &kos_obj,
        &kos.sop_uid,
        study_uid,
    );
    if refs.is_empty() {
        fail(
            tx,
            ctx,
            tab_id,
            "KOS contains no resolvable references.".to_owned(),
        );
        return;
    }

    let mut images: Vec<ReferencedImage> = Vec::new();
    let mut seg_refs: Vec<KosRef> = Vec::new();
    let mut struct_refs: Vec<KosRef> = Vec::new();
    let mut dose_refs: Vec<DoseRef> = Vec::new();
    let mut reg_refs: Vec<KosRef> = Vec::new();
    let mut pm_refs: Vec<KosRef> = Vec::new();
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
            // A baseline and the standard RT objects it also references are
            // two representations of one treatment, never mixed (plan-73):
            // those form a bundle of their own.
            RefKind::RtStruct | RefKind::RtDose if baseline => {
                debug!("KOS: baseline ignores standard RT object {}", r.sop_uid)
            }
            RefKind::RtStruct => struct_refs.push(r),
            RefKind::RtDose => dose_refs.push(DoseRef {
                r,
                for_uid: String::new(),
                header: None,
            }),
            RefKind::Reg => reg_refs.push(r),
            // The bundle's doses come with the bundle.
            RefKind::ParametricMap if baseline => {}
            RefKind::ParametricMap => pm_refs.push(r),
            RefKind::Skip => debug!(
                "KOS: ignoring reference {} ({})",
                r.sop_uid, r.sop_class_uid
            ),
        }
    }

    // ── 3. Parametric Maps: doses after a header read, never images ────────
    dose_refs.extend(route_parametric_maps(backend, &pm_refs, study_uid));

    // ── 4. Fetch & parse the SEG / RTSTRUCT / REG objects up-front ─────────
    let seg_parsed: Vec<super::seg_worker::ParsedSegInstance> =
        fetch_objects(backend, &seg_refs, study_uid, None)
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
        fetch_objects(backend, &struct_refs, study_uid, None)
            .into_iter()
            .map(|obj| parse_rtstruct(&obj))
            .collect();

    // One graph of the referenced registrations, for the overlays and the
    // alternate image sets alike.
    let regs: Vec<Vec<RegItem>> = fetch_objects(backend, &reg_refs, study_uid, None)
        .into_iter()
        .map(|obj| parse_registration_items(&obj))
        .filter(|items| !items.is_empty())
        .collect();
    let graph = ForGraph::from_regs(&regs);

    // ── 5. Group images by series & pick the canvas (overlay-frame) set ─────
    // A KOS can reference several image sets in different frames of reference.
    // The viewer's canvas is the set the overlays were defined on (an
    // RTSTRUCT/SEG source series), else the set with the most images; a
    // baseline's is the set in its primary dose's frame. Only its images become
    // the background volume; the others are offered as swappable alternates.
    let image_groups = group_images_by_series(&images);
    let ref_group_idx = match &mode {
        Mode::Viewer => choose_reference_group(&image_groups, &struct_parsed, &seg_parsed),
        Mode::Baseline { doses, .. } => {
            let fors = group_frames_of_reference(backend, &image_groups, study_uid);
            let anchor = doses[0].frame_of_reference_uid.as_str();
            fors.iter()
                .position(|f| !anchor.is_empty() && f.as_deref() == Some(anchor))
        }
    };
    let reference_images: Vec<ReferencedImage> = ref_group_idx
        .map(|i| image_groups[i].refs.clone())
        .unwrap_or_default();

    // ── 6. Build the background (canvas) volume ────────────────────────────
    let kos_origin = ReferenceOrigin::new("KO", "", &kos.sop_uid);
    let background = match &mode {
        Mode::Viewer => build_background(
            backend,
            study_uid,
            &kos_origin,
            &reference_images,
            &struct_parsed,
            &seg_parsed,
            &dose_refs,
            tab_id,
            tx,
            ctx,
        ),
        Mode::Baseline { doses, .. } => build_baseline_background(
            backend,
            study_uid,
            &kos_origin,
            &reference_images,
            &doses[0],
            tab_id,
            tx,
            ctx,
        ),
    };
    let Some(bg) = background else {
        // The builder already reported the error.
        return;
    };

    // How everything in another frame reaches the canvas's.
    let mut frames: Vec<&str> = Vec::new();
    frames.extend(seg_parsed.iter().map(|p| p.frame_of_reference_uid.as_str()));
    frames.extend(
        struct_parsed
            .iter()
            .map(|p| p.frame_of_reference_uid.as_str()),
    );
    frames.extend(dose_refs.iter().map(|d| d.for_uid.as_str()));
    if let Mode::Baseline { doses, .. } = &mode {
        frames.extend(doses.iter().map(|d| d.frame_of_reference_uid.as_str()));
    }
    let placement = placement_for(bg.reference_for_uid.as_deref(), frames, &graph);

    // ── 7. The baseline's primary dose, through the bundle's selection ─────
    if let Mode::Baseline { doses, initial } = &mode {
        let as_primary = ref_group_idx.is_none();
        // A dose that is the volume is the primary one: the canvas is its grid.
        let initial = if as_primary {
            0
        } else {
            (*initial).min(doses.len() - 1)
        };
        let _ = tx.send(TaskResult::DosePlacementReady {
            tab_id,
            placement: placement.clone(),
            as_primary,
        });
        let placement = Some(Arc::new(placement.clone()));
        let backend = Arc::clone(backend);
        let selection = vec![(initial, doses[initial].clone())];
        let (tx, ctx) = (tx.clone(), ctx.clone());
        // In parallel with the structures and images below; when the dose is
        // the canvas it is the image, and nothing else comes first.
        std::thread::spawn(move || {
            load_dose_selection(
                backend,
                selection,
                HashMap::new(),
                as_primary,
                placement,
                FirstImageGate::open(),
                tab_id,
                tx,
                ctx,
            );
        });
    }

    // ── 8. Materialize overlaid structures (SEG + RTSTRUCT) ─────────────────
    // Each parsed object stamps its structures with a source descriptor so the
    // ROI table can group them per origin. Grouping keys: SEG series UID (so
    // several instances of one SEG series merge), RTSTRUCT SOP UID (each
    // structure set is its own group). A synthetic per-loop key stands in for
    // an unresolved UID so distinct sources never accidentally merge.
    // Structures are appended in reference order; ones that cannot be placed
    // are never appended, so nothing downstream is renumbered.
    let mut structures: Vec<Structure3D> = Vec::new();
    let mut not_shown: Vec<String> = Vec::new();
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
        let to_canvas = match placement.frame_of(&parsed.frame_of_reference_uid) {
            DoseFrame::Canvas => None,
            DoseFrame::Registered(m) => Some(m),
            DoseFrame::Unregistered => {
                not_shown.push(format!(
                    "{} segment(s) of SEG \"{}\"",
                    parsed.segments.len(),
                    parsed.series_description
                ));
                continue;
            }
        };
        structures.extend(materialize_segments_placed(
            parsed.segments,
            bg.origin_mm,
            &source,
            to_canvas.as_ref(),
        ));
    }
    for (i, parsed) in struct_parsed.into_iter().enumerate() {
        // Contours are not transformed yet (plan-73 follow-up): a structure
        // set in another frame is not shown rather than misplaced.
        if placement.frame_of(&parsed.frame_of_reference_uid) != DoseFrame::Canvas {
            not_shown.push(format!(
                "{} structure(s) of RTSTRUCT \"{}\"",
                parsed.structures.len(),
                parsed.ss_label
            ));
            continue;
        }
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
        // Empty label: keep the tab label set when the tab was opened.
        let _ = tx.send(TaskResult::Structures3DReady {
            tab_id,
            structures,
            label: String::new(),
        });
    }
    if !not_shown.is_empty() {
        let _ = tx.send(TaskResult::SeriesViewerWarning {
            tab_id,
            message: format!(
                "Some structures are not shown: their frame of reference is not registered \
                 to the image.\n{}",
                not_shown.join("\n")
            ),
        });
    }

    // ── 9. Finalize the streamed volume (if any) ───────────────────────────
    if bg.streamed {
        let _ = tx.send(TaskResult::SeriesViewerTotal {
            tab_id,
            total: bg.total_frames,
        });
        let _ = tx.send(TaskResult::SeriesViewerDone { tab_id });
    }

    // ── 10. Dose overlays (the viewer only) ────────────────────────────────
    // Skip the dose already consumed as the primary volume, if any.
    for d in &dose_refs {
        if bg.primary_dose_sop.as_deref() == Some(d.r.sop_uid.as_str()) {
            continue;
        }
        let ru = ref_uids(&d.r, study_uid);
        load_dose_overlay(
            Arc::clone(backend),
            ru.0,
            ru.1,
            ru.2,
            ru.3,
            Some(&placement),
            tab_id,
            tx.clone(),
            ctx.clone(),
        );
    }

    // ── 11. Alternate background image sets (registration swap) ────────────
    // Build the other referenced image series as swappable bases, placed under
    // the fixed overlays via the referenced REG objects. Done last: the canvas
    // is already on screen, so this progressively enriches the tab.
    let alt_skip = ref_group_idx.unwrap_or(usize::MAX);
    if image_groups.len() > usize::from(ref_group_idx.is_some()) {
        let alt = build_alt_bases(
            backend,
            study_uid,
            &image_groups,
            alt_skip,
            bg.reference_for_uid.as_deref(),
            &graph,
        );
        if !alt.is_empty() {
            let _ = tx.send(TaskResult::BaseImageSetsReady { tab_id, sets: alt });
        }
    }
}

/// Read each Parametric Map's header and keep the doses: a dose map becomes
/// a dose reference (its frame of reference known), a DVH cutout or any other
/// map is skipped.
fn route_parametric_maps(
    backend: &Arc<dyn DicomBackend>,
    pm_refs: &[KosRef],
    fallback_study: &str,
) -> Vec<DoseRef> {
    let mut out = Vec::new();
    let headers = fetch_slots(backend, pm_refs, fallback_study, Some(TAG_STOP_PM_HEADER));
    for (r, header) in pm_refs.iter().zip(headers) {
        let Some(header) = header else { continue };
        match dose_pm_role(&header) {
            Some(DosePmRole::Dose { content_label }) => {
                debug!("KOS: dose Parametric Map {} ({content_label})", r.sop_uid);
                out.push(DoseRef {
                    r: r.clone(),
                    for_uid: prim_str(&header, TAG_FRAME_OF_REFERENCE_UID),
                    header: Some(header),
                });
            }
            Some(DosePmRole::DvhCutout) => {
                debug!("KOS: skipping DVH cutout {}", r.sop_uid)
            }
            None => debug!("KOS: skipping Parametric Map {}: not a dose", r.sop_uid),
        }
    }
    out
}

/// The transforms from every frame in `frames` that is not the canvas's into
/// the canvas's, as far as the registrations reach. Without a known canvas
/// frame the placement is empty and everything counts as in the canvas frame
/// (the lenient behaviour from before frames were checked).
fn placement_for<'a>(
    canvas_for: Option<&str>,
    frames: impl IntoIterator<Item = &'a str>,
    graph: &ForGraph,
) -> DosePlacement {
    let Some(canvas) = canvas_for.filter(|c| !c.is_empty()) else {
        return DosePlacement::default();
    };
    let mut to_canvas = HashMap::new();
    for f in frames {
        if f.is_empty() || f == canvas || to_canvas.contains_key(f) {
            continue;
        }
        if let Some(m) = graph.transform_between(f, canvas) {
            to_canvas.insert(f.to_owned(), m);
        }
    }
    DosePlacement {
        canvas_for: canvas.to_owned(),
        to_canvas,
    }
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
    /// Frame of Reference UID of the canvas volume: overlays and alternate
    /// image sets are placed relative to it. `None` when unknown.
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
    dose_refs: &[DoseRef],
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Option<Background> {
    let empty_geom = std::collections::HashMap::new();
    let non_empty = |s: &str| (!s.is_empty()).then(|| s.to_owned());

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
            reference_for_uid: decoded
                .frame_of_reference_uid
                .or_else(|| non_empty(&parsed.frame_of_reference_uid)),
        });
    }

    // (c) No images, but a SEG carries its own source-image references, or (as a
    //     last resort) its self-contained geometry to synthesize an empty volume.
    //     The SEG's source images share its frame of reference.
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
                    reference_for_uid: non_empty(&parsed.frame_of_reference_uid),
                });
            }
        }
        // Synthesize an empty volume spanning the segments of the first SEG's
        // frame of reference; the others are placed into it like any overlay.
        let canvas_for = seg_parsed[0].frame_of_reference_uid.clone();
        let all_segments: Vec<_> = seg_parsed
            .iter()
            .filter(|p| p.frame_of_reference_uid == canvas_for)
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
                reference_for_uid: non_empty(&canvas_for),
            });
        }
    }

    // (d) Dose-only KOS: load the first dose as the primary volume.
    if let Some(first) = dose_refs.first() {
        let ru = ref_uids(&first.r, kos_study_uid);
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
            origin_mm: first
                .header
                .as_ref()
                .and_then(|h| pm_volume_origin(h))
                .unwrap_or([0.0, 0.0, 0.0]),
            ref_image_geometry: empty_geom,
            streamed: false,
            total_frames: 0,
            primary_dose_sop: Some(first.r.sop_uid.clone()),
            reference_for_uid: non_empty(&first.for_uid),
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

/// A baseline's canvas: the image set in the primary dose's frame of
/// reference when the KOS has one, else the dose itself — whose volume the
/// dose selection delivers; only its origin is needed here, read from its
/// header.
#[allow(clippy::too_many_arguments)]
fn build_baseline_background(
    backend: &Arc<dyn DicomBackend>,
    kos_study_uid: &str,
    kos_origin: &ReferenceOrigin,
    images: &[ReferencedImage],
    primary: &RtDoseInfo,
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Option<Background> {
    let dose_for = (!primary.frame_of_reference_uid.is_empty())
        .then(|| primary.frame_of_reference_uid.clone());
    if !images.is_empty() {
        let decoded =
            decode_reference_images(backend, images, kos_study_uid, kos_origin, tab_id, tx, ctx)?;
        return Some(Background {
            origin_mm: decoded.origin_mm,
            ref_image_geometry: decoded.ref_image_geometry,
            streamed: true,
            total_frames: decoded.total_frames,
            primary_dose_sop: None,
            reference_for_uid: decoded.frame_of_reference_uid.or(dose_for),
        });
    }
    let header = backend
        .get_instance_object_until(
            &primary.study_uid,
            &primary.series_uid,
            &primary.sop_uid,
            &primary.sop_class_uid,
            TAG_STOP_PM_HEADER,
        )
        .map_err(|e| warn!("KOS: primary dose header unavailable: {e}"))
        .ok();
    let Some(origin_mm) = header.as_ref().and_then(|h| pm_volume_origin(h)) else {
        fail(
            tx,
            ctx,
            tab_id,
            "The baseline's dose has no usable geometry and no image set shares its frame \
             of reference."
                .to_owned(),
        );
        return None;
    };
    Some(Background {
        origin_mm,
        ref_image_geometry: std::collections::HashMap::new(),
        streamed: false,
        total_frames: 0,
        primary_dose_sop: Some(primary.sop_uid.clone()),
        reference_for_uid: dose_for,
    })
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
    let mut overlay_series: HashSet<&str> = HashSet::new();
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

/// The frame of reference of each image group, read from one header per group
/// (up to the Frame of Reference UID only). `None` where it could not be read.
fn group_frames_of_reference(
    backend: &Arc<dyn DicomBackend>,
    groups: &[ImageGroup],
    fallback_study: &str,
) -> Vec<Option<String>> {
    let firsts: Vec<KosRef> = groups
        .iter()
        .filter_map(|g| g.refs.first())
        .map(|img| KosRef {
            sop_uid: img.sop_instance_uid.clone(),
            sop_class_uid: img.sop_class_uid.clone(),
            study_uid: img.study_instance_uid.clone(),
            series_uid: img.series_instance_uid.clone(),
        })
        .collect();
    fetch_slots(backend, &firsts, fallback_study, Some(TAG_STOP_AFTER_FOR))
        .into_iter()
        .map(|h| {
            h.map(|h| prim_str(&h, TAG_FRAME_OF_REFERENCE_UID))
                .filter(|f: &String| !f.is_empty())
        })
        .collect()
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
    graph: &ForGraph,
) -> Vec<BaseImageSetMsg> {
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
/// regardless of completion order; unavailable ones are logged and dropped.
/// `stop_tag` reads headers only.
fn fetch_objects(
    backend: &Arc<dyn DicomBackend>,
    refs: &[KosRef],
    fallback_study: &str,
    stop_tag: Option<Tag>,
) -> Vec<DefaultDicomObject> {
    fetch_slots(backend, refs, fallback_study, stop_tag)
        .into_iter()
        .flatten()
        .collect()
}

/// [`fetch_objects`], keeping one slot per reference (`None` where the object
/// was unavailable) so results stay paired with their references.
fn fetch_slots(
    backend: &Arc<dyn DicomBackend>,
    refs: &[KosRef],
    fallback_study: &str,
    stop_tag: Option<Tag>,
) -> Vec<Option<DefaultDicomObject>> {
    let items: Vec<RetrieveRef> = refs
        .iter()
        .map(|r| {
            let (study, series, sop, class) = ref_uids(r, fallback_study);
            RetrieveRef::new(study, series, sop, class)
        })
        .collect();
    let mut slots: Vec<Option<DefaultDicomObject>> =
        std::iter::repeat_with(|| None).take(items.len()).collect();
    if items.is_empty() {
        return slots;
    }
    if let Err(e) = backend.get_instance_objects(&items, stop_tag, &mut |out| match out.object {
        Ok(obj) => slots[out.index] = Some(obj),
        Err(e) => warn!(
            "KOS: referenced instance {} unavailable: {e}",
            out.item.sop_uid
        ),
    }) {
        warn!("KOS: batch retrieval failed: {e}");
    }
    slots
}

fn fail(tx: &mpsc::Sender<TaskResult>, ctx: &egui::Context, tab_id: TabId, error: String) {
    let _ = tx.send(TaskResult::SeriesViewerError { tab_id, error });
    ctx.request_repaint();
}

fn prim_str(obj: &DefaultDicomObject, tag: Tag) -> String {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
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
    let mut seen_sop: HashSet<String> = HashSet::new();
    let mut visited_kos: HashSet<String> = HashSet::new();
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
    seen_sop: &mut HashSet<String>,
    visited_kos: &mut HashSet<String>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::for_graph::RegItem;

    const SOP_CT: &str = "1.2.840.10008.5.1.4.1.1.2";

    #[test]
    fn references_are_classified() {
        assert!(matches!(classify(SOP_CT), RefKind::Image));
        assert!(matches!(classify(SOP_RTSTRUCT), RefKind::RtStruct));
        // Spatial REG is used to place image sets; deformable REG is skipped.
        assert!(matches!(classify(SOP_REG_SPATIAL), RefKind::Reg));
        assert!(matches!(classify(SOP_REG_DEFORMABLE), RefKind::Skip));
    }

    #[test]
    fn nested_kos_is_not_classified_as_image() {
        assert!(matches!(classify(SOP_KOS), RefKind::Skip));
    }

    /// Regression: vendor Raw Data objects (no pixels, often sharing the
    /// dose's frame of reference) became one-instance image sets and could be
    /// picked as a baseline's canvas.
    #[test]
    fn raw_data_and_presentation_states_are_not_images() {
        assert!(matches!(
            classify("1.2.840.10008.5.1.4.1.1.66"),
            RefKind::Skip
        ));
        assert!(matches!(
            classify("1.2.840.10008.5.1.4.1.1.11.2"),
            RefKind::Skip
        ));
        assert!(matches!(
            classify("1.2.840.10008.5.1.4.1.1.88.33"),
            RefKind::Skip
        ));
        assert!(matches!(
            classify("1.2.840.10008.5.1.4.1.1.4"),
            RefKind::Image
        ));
    }

    /// Plan-73: a Parametric Map is never an image set — a dose series with
    /// cutouts in several frames would otherwise become a background.
    #[test]
    fn a_parametric_map_is_not_an_image() {
        assert!(matches!(
            classify(SOP_PARAMETRIC_MAP),
            RefKind::ParametricMap
        ));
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
        let mut seen = HashSet::new();
        let mut visited = HashSet::new();
        let mut pending = Vec::new();
        ingest(batch, &mut result, &mut seen, &mut visited, &mut pending);

        // The image is a loadable leaf; the nested KOS is queued for expansion.
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].sop_uid, "1.img");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].sop_uid, "1.nested.ko");
    }

    fn translation(x: f32) -> [[f32; 4]; 4] {
        let mut m = identity4();
        m[0][3] = x;
        m
    }

    /// One REG relating the MR to the CT (its RCS); the PET is in no REG.
    fn graph() -> ForGraph {
        ForGraph::from_regs(&[vec![
            RegItem {
                for_uid: "CT".to_owned(),
                matrix: identity4(),
            },
            RegItem {
                for_uid: "MR".to_owned(),
                matrix: translation(7.0),
            },
        ]])
    }

    /// KOS frame routing (plan-73 §2): an object in the canvas frame stays, one
    /// in a registered frame is moved, one in an unconnected frame is refused.
    #[test]
    fn objects_are_routed_by_their_frame_of_reference() {
        let p = placement_for(Some("CT"), ["CT", "MR", "PET", ""], &graph());
        assert_eq!(p.frame_of("CT"), DoseFrame::Canvas);
        assert_eq!(p.frame_of("MR"), DoseFrame::Registered(translation(7.0)));
        assert_eq!(p.frame_of("PET"), DoseFrame::Unregistered);
        // An object without a frame is shown as it is.
        assert_eq!(p.frame_of(""), DoseFrame::Canvas);
    }

    /// Without a known canvas frame nothing can be checked: everything is
    /// placed as before.
    #[test]
    fn an_unknown_canvas_frame_places_everything_as_is() {
        let p = placement_for(None, ["MR", "PET"], &graph());
        assert_eq!(p.frame_of("PET"), DoseFrame::Canvas);
    }
}
