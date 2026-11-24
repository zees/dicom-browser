use crate::app::types::TabId;
use log::{debug, error, info, warn};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, mpsc};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};
use egui::Color32;

use crate::backend::{DicomBackend, InstanceRef, modality_from_sop_class_uid};
use crate::model::{
    ContourGeometricType, ContourGeometry, ContourSamplingMetadata, RoiSummary, RtImageRef,
    RtStructDetail, RtStructInfo, SamplingGeometry, SamplingGeometrySource, Structure3D,
    StructureGeometry, StructureSource,
};

use super::object_download::{DownloadReport, retrieve_reporting};
use super::series_worker::decode_instance;
use super::types::TaskResult;
use crate::dicomhelper::read::prim_str;
use dicom_dictionary_std::tags;

/// Advance the retrieve counter and publish it. Every reference — retrieved,
/// unresolvable or undecodable — bumps it exactly once, so the readout stays
/// monotonic and always reaches its total even when instances are skipped.
fn bump_retrieve_progress(
    tx: &mpsc::Sender<TaskResult>,
    tab_id: TabId,
    retrieved: &mut usize,
    total: usize,
) {
    *retrieved += 1;
    let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
        tab_id,
        retrieved: *retrieved,
        total,
    });
}

#[derive(Clone, PartialEq)]
pub(crate) struct ReferencedImage {
    pub(crate) sop_instance_uid: String,
    pub(crate) sop_class_uid: String,
    pub(crate) study_instance_uid: String,
    pub(crate) series_instance_uid: String,
}

impl From<ReferencedImage> for RtImageRef {
    fn from(r: ReferencedImage) -> Self {
        RtImageRef {
            study_uid: r.study_instance_uid,
            series_uid: r.series_instance_uid,
            sop_uid: r.sop_instance_uid,
            sop_class_uid: r.sop_class_uid,
        }
    }
}

impl From<&RtImageRef> for ReferencedImage {
    fn from(r: &RtImageRef) -> Self {
        ReferencedImage {
            sop_instance_uid: r.sop_uid.clone(),
            sop_class_uid: r.sop_class_uid.clone(),
            study_instance_uid: r.study_uid.clone(),
            series_instance_uid: r.series_uid.clone(),
        }
    }
}

/// The object whose reference sequence listed a set of images (the RTSTRUCT, the
/// KOS, …). Carried into retrieval/decoding failures so the message names *where*
/// the unreadable reference lives, not only the image that could not be read.
#[derive(Clone)]
pub(super) struct ReferenceOrigin {
    /// Modality of the referencing object ("RTSTRUCT", "KO", …).
    modality: String,
    /// Human-readable label (StructureSetLabel, document title, …); may be empty.
    label: String,
    /// SOP Instance UID of the referencing object; may be empty.
    sop_uid: String,
}

impl ReferenceOrigin {
    pub(super) fn new(modality: &str, label: &str, sop_uid: &str) -> Self {
        Self {
            modality: modality.trim().to_owned(),
            label: label.trim().to_owned(),
            sop_uid: sop_uid.trim().to_owned(),
        }
    }

    fn describe(&self) -> String {
        let mut s = if self.modality.is_empty() {
            "referencing object".to_owned()
        } else {
            self.modality.clone()
        };
        if !self.label.is_empty() {
            s.push_str(&format!(" \"{}\"", self.label));
        }
        if !self.sop_uid.is_empty() {
            s.push_str(&format!(" [{}]", self.sop_uid));
        }
        s
    }
}

/// Format a per-image retrieval/decoding failure with the full reference context:
/// the referenced SOP Class (with its implied modality when we recognize it), the
/// study/series the reference points into, and the object that carries it.
///
/// `action` is the failed verb ("retrieve" / "decode"). The underlying error goes
/// last so the most specific cause is the final line.
fn reference_failure_message(
    action: &str,
    img_ref: &ReferencedImage,
    study_uid: &str,
    origin: &ReferenceOrigin,
    err: &str,
) -> String {
    let sop_class = if img_ref.sop_class_uid.is_empty() {
        "(not stated in the reference)".to_owned()
    } else {
        match modality_from_sop_class_uid(&img_ref.sop_class_uid) {
            "" => img_ref.sop_class_uid.clone(),
            modality => format!("{} ({modality})", img_ref.sop_class_uid),
        }
    };
    fn uid_or_dash(uid: &str) -> &str {
        if uid.is_empty() { "(unknown)" } else { uid }
    }

    format!(
        "Could not {action} referenced image {sop}\n\
         SOP Class: {sop_class}\n\
         Referenced from: {origin}\n\
         Study: {study}\n\
         Series: {series}\n\
         {err}",
        sop = img_ref.sop_instance_uid,
        origin = origin.describe(),
        study = uid_or_dash(study_uid),
        series = uid_or_dash(&img_ref.series_instance_uid),
    )
}

/// How many skipped-image details to put in the UI notice; the rest only go to
/// the log, which already has every one of them.
const MAX_SHOWN_FAILURES: usize = 3;

/// Summarize the images skipped during a reference load: how many, why (the
/// first few in full), and whether the surviving slices still form a gap-free
/// stack.
fn skipped_images_warning(
    failures: &[String],
    total_instances: usize,
    loaded_positions: &HashMap<String, [f32; 3]>,
    iop: Option<[f32; 6]>,
) -> String {
    let mut msg = format!(
        "{} of {total_instances} referenced images could not be loaded and were skipped.",
        failures.len()
    );
    if let Some(gaps) = describe_slice_gaps(loaded_positions, iop) {
        msg.push_str("\n\n");
        msg.push_str(&gaps);
    }
    for failure in failures.iter().take(MAX_SHOWN_FAILURES) {
        msg.push_str("\n\n");
        msg.push_str(failure);
    }
    if failures.len() > MAX_SHOWN_FAILURES {
        msg.push_str(&format!(
            "\n\n… and {} more, see the log.",
            failures.len() - MAX_SHOWN_FAILURES
        ));
    }
    msg
}

/// Detect holes in the stack of slices that *did* load, by projecting their
/// ImagePositionPatient onto the slice normal and comparing consecutive steps
/// against the median step.
///
/// This matters because the volume is stacked at a single uniform slice spacing:
/// a missing image at the end of the stack costs nothing, but a missing one in
/// the middle pulls everything beyond it one slice closer, so the image data —
/// not the contours, which keep their own patient coordinates — ends up shifted
/// against the structures. Returns `None` when the stack is uniform or too short
/// to judge.
fn describe_slice_gaps(
    loaded_positions: &HashMap<String, [f32; 3]>,
    iop: Option<[f32; 6]>,
) -> Option<String> {
    if loaded_positions.len() < 3 {
        return None;
    }
    let normal = iop.map_or([0.0, 0.0, 1.0], slice_normal_from_iop);
    let len = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
    if len <= f32::EPSILON {
        return None;
    }

    let mut offsets: Vec<f32> = loaded_positions
        .values()
        .map(|p| (p[0] * normal[0] + p[1] * normal[1] + p[2] * normal[2]) / len)
        .collect();
    offsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let mut steps: Vec<f32> = offsets.windows(2).map(|w| w[1] - w[0]).collect();
    let mut sorted_steps = steps.clone();
    sorted_steps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Lower median: with an even number of steps the *smaller* middle value is
    // the one that represents the intended spacing — the larger one may itself
    // be a gap.
    let median = sorted_steps[(sorted_steps.len() - 1) / 2];
    if median <= f32::EPSILON {
        return None;
    }

    steps.retain(|s| *s > median * 1.5);
    if steps.is_empty() {
        return None;
    }
    Some(format!(
        "The remaining slices leave {} gap(s) in the stack (largest {:.1} mm at a {:.1} mm slice \
         spacing). The volume is stacked at uniform spacing, so image data beyond a gap is \
         displayed shifted against the contours — the contours themselves stay correct.",
        steps.len(),
        steps.iter().copied().fold(0.0f32, f32::max),
        median
    ))
}

pub(crate) struct ParsedContour {
    pub(crate) ref_sop_instance_uid: String,
    sampling_geometry: Option<SamplingGeometry>,
    pub(crate) geometric_type: ContourGeometricType,
    pub(crate) points_patient_mm: Vec<[f32; 3]>,
}

pub(crate) struct ParsedStructure {
    pub(crate) name: String,
    pub(crate) interpreted_type: String,
    /// Referenced ROI Number (3006,0084) of the ROI Contour item; `None` when
    /// absent or unparsable.
    pub(crate) roi_number: Option<i32>,
    pub(crate) color: Color32,
    sampling_geometry: Option<SamplingGeometry>,
    pub(crate) contours: Vec<ParsedContour>,
}

pub(crate) struct ParsedRtStruct {
    pub(crate) referenced_images: Vec<ReferencedImage>,
    pub(crate) structures: Vec<ParsedStructure>,
    pub(crate) ss_label: String,
    /// SOP Instance UID (0008,0018) of the RTSTRUCT object — the grouping key
    /// for structures originating from this structure set.
    pub(crate) sop_uid: String,
    /// Frame of Reference UID of the first Referenced Frame of Reference
    /// (3006,0010) item — the frame the contours are in. Empty when absent.
    pub(crate) frame_of_reference_uid: String,
}

/// Load an RT Structure Set and the images it references into an MPR tab.
///
/// `cached` is what the RT Bundles scan read out of this same structure set,
/// when the patient's overview has it. With its image references the images
/// load — and show — without waiting for the structure set; see
/// [`load_from_cached_references`]. Without them, the structure set is
/// retrieved first and names the images.
pub(super) fn load_rtstruct_into_mpr(
    backend: Arc<dyn DicomBackend>,
    rtstruct: InstanceRef,
    cached: Option<RtStructInfo>,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let t_start = std::time::Instant::now();
    let rt = rtstruct;
    let cached = cached.filter(|c| c.sop_uid == rt.sop_uid && !c.referenced_images.is_empty());
    if let Some(info) = cached {
        load_from_cached_references(&backend, &rt, &info, tab_id, &tx, &ctx);
        return;
    }

    let Some((parsed, decoded)) = retrieve_rtstruct(&backend, &rt, tab_id, &tx, &ctx)
        .and_then(|parsed| load_images_after_rtstruct(&backend, &rt, parsed, tab_id, &tx, &ctx))
    else {
        return;
    };

    let source = StructureSource {
        modality: "RTSTRUCT".to_owned(),
        label: parsed.ss_label.clone(),
        key: rt.sop_uid.clone(),
    };
    let structures = materialize_structures(
        parsed.structures,
        &decoded.ref_image_geometry,
        decoded.origin_mm,
        &source,
    );

    let _ = tx.send(TaskResult::Structures3DReady {
        tab_id,
        structures,
        label: parsed.ss_label,
    });
    let _ = tx.send(TaskResult::SeriesViewerTotal {
        tab_id,
        total: decoded.total_frames,
    });
    let _ = tx.send(TaskResult::SeriesViewerDone { tab_id });
    info!(
        "[load-timing] tab {tab_id}: structures materialized, SeriesViewerDone sent {:.0} ms after start",
        t_start.elapsed().as_secs_f64() * 1000.0
    );
    ctx.request_repaint();
}

/// Retrieve and parse the structure set, reporting a failure to the tab.
fn retrieve_rtstruct(
    backend: &Arc<dyn DicomBackend>,
    rt: &InstanceRef,
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Option<ParsedRtStruct> {
    let t_start = std::time::Instant::now();
    let rt_obj = match retrieve_reporting(
        &**backend,
        rt,
        "RT Structure Set",
        &DownloadReport { tab_id, tx, ctx },
    ) {
        Ok(o) => o,
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_id,
                error: format!("Could not retrieve RT Structure Set: {e}"),
            });
            ctx.request_repaint();
            return None;
        }
    };
    let retrieve_ms = t_start.elapsed().as_secs_f64() * 1000.0;

    let t_parse = std::time::Instant::now();
    let parsed = parse_rtstruct(&rt_obj);
    info!(
        "[load-timing] tab {tab_id}: RTSTRUCT retrieve+object parse {retrieve_ms:.0} ms, \
         contour parse {:.0} ms, {} referenced image(s)",
        t_parse.elapsed().as_secs_f64() * 1000.0,
        parsed.referenced_images.len()
    );
    // Everything needed is in `parsed` now. Freeing the object — a 7.5 MB
    // structure set is tens of thousands of small allocations — left a ~30 ms
    // gap in the load timings, and this thread is on the path to the first
    // image, so it happens elsewhere.
    std::thread::spawn(move || {
        let t_free = std::time::Instant::now();
        drop(rt_obj);
        info!(
            "[load-timing] tab {tab_id}: RTSTRUCT object freed in {:.0} ms",
            t_free.elapsed().as_secs_f64() * 1000.0
        );
    });
    Some(parsed)
}

/// The sequential path: retrieve the images the parsed structure set references.
fn load_images_after_rtstruct(
    backend: &Arc<dyn DicomBackend>,
    rt: &InstanceRef,
    parsed: ParsedRtStruct,
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Option<(ParsedRtStruct, DecodedRefImages)> {
    if parsed.referenced_images.is_empty() {
        let _ = tx.send(TaskResult::SeriesViewerError {
            tab_id,
            error: "RT Structure Set has no referenced images.".to_owned(),
        });
        ctx.request_repaint();
        return None;
    }

    let origin = ReferenceOrigin::new("RTSTRUCT", &parsed.ss_label, &rt.sop_uid);
    let t_images = std::time::Instant::now();
    let decoded = decode_reference_images(
        backend,
        &parsed.referenced_images,
        &rt.study_uid,
        &origin,
        tab_id,
        tx,
        ctx,
    )?;
    info!(
        "[load-timing] tab {tab_id}: {} image frame(s) retrieved+decoded in {:.0} ms",
        decoded.total_frames,
        t_images.elapsed().as_secs_f64() * 1000.0
    );
    Some((parsed, decoded))
}

/// Load the images from the references the RT Bundles scan cached, without
/// waiting for the structure set.
///
/// A second thread retrieves and parses the structure set. Meanwhile this one
/// streams the images to the tab as they decode and releases the volume as
/// soon as the last one is in; the structures follow once the structure set is
/// parsed, the same order the SEG viewer uses. The cached list is used as is —
/// see `RtStructInfo::referenced_images` — with no comparison against the
/// parsed structure set.
fn load_from_cached_references(
    backend: &Arc<dyn DicomBackend>,
    rt: &InstanceRef,
    cached: &RtStructInfo,
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) {
    let t_start = std::time::Instant::now();
    let refs: Vec<ReferencedImage> = cached
        .referenced_images
        .iter()
        .map(ReferencedImage::from)
        .collect();
    // The label only names the structure set in failure messages, and the cache
    // read it from this same object.
    let origin = ReferenceOrigin::new("RTSTRUCT", &cached.ss_label, &rt.sop_uid);
    info!(
        "[load-timing] tab {tab_id}: loading {} image(s) from cached references, not waiting for the RTSTRUCT",
        refs.len()
    );

    std::thread::scope(|scope| {
        let structure_set = scope.spawn(|| retrieve_rtstruct(backend, rt, tab_id, tx, ctx));

        let decoded =
            decode_reference_images(backend, &refs, &rt.study_uid, &origin, tab_id, tx, ctx);
        if let Some(d) = &decoded {
            let _ = tx.send(TaskResult::SeriesViewerTotal {
                tab_id,
                total: d.total_frames,
            });
            let _ = tx.send(TaskResult::SeriesViewerDone { tab_id });
            ctx.request_repaint();
            info!(
                "[load-timing] tab {tab_id}: {} image frame(s) retrieved+decoded, SeriesViewerDone sent {:.0} ms after start",
                d.total_frames,
                t_start.elapsed().as_secs_f64() * 1000.0
            );
        }

        let parsed = match structure_set.join() {
            Ok(parsed) => parsed,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        // Without images or without a structure set there is nothing to place
        // structures on; whichever failed has already reported it.
        let (Some(parsed), Some(decoded)) = (parsed, decoded) else {
            return;
        };
        let source = StructureSource {
            modality: "RTSTRUCT".to_owned(),
            label: parsed.ss_label.clone(),
            key: rt.sop_uid.to_owned(),
        };
        let structures = materialize_structures(
            parsed.structures,
            &decoded.ref_image_geometry,
            decoded.origin_mm,
            &source,
        );
        let _ = tx.send(TaskResult::Structures3DReady {
            tab_id,
            structures,
            label: parsed.ss_label,
        });
        ctx.request_repaint();
        info!(
            "[load-timing] tab {tab_id}: structures materialized, sent {:.0} ms after start",
            t_start.elapsed().as_secs_f64() * 1000.0
        );
    });
}

/// Per-SOP sampling geometry plus the derived volume origin, produced by
/// [`decode_reference_images`].
pub(super) struct DecodedRefImages {
    pub ref_image_geometry: HashMap<String, SamplingGeometry>,
    pub origin_mm: [f32; 3],
    pub total_frames: usize,
    /// FrameOfReferenceUID (0020,0052) of the decoded images, if present. Used to
    /// place other image sets relative to this one in a registration graph.
    pub frame_of_reference_uid: Option<String>,
}

/// Retrieve and decode a set of referenced image instances, streaming their
/// frames to the given MPR tab (via `SeriesViewerFrame` and the accompanying
/// WL / spacing / IOP / modality / native-ref / progress messages) and
/// collecting the per-SOP [`SamplingGeometry`] and the volume origin.
///
/// Shared by the RTSTRUCT viewer and the KOS composite viewer.
///
/// Individual images that cannot be resolved, retrieved or decoded are **logged
/// and skipped**, not fatal: an RTSTRUCT is still fully reconstructable from its
/// contours, which carry their own patient-mm coordinates, and the remaining
/// slices still provide the sampling geometry. The load only fails (a
/// `SeriesViewerError`, returning `None`) when *no* frame could be decoded at
/// all. Skipped images are summarized in a `SeriesViewerWarning`, including a
/// check for a resulting gap in the slice stack (see
/// [`describe_slice_gaps`] — the volume is stacked at uniform spacing, so a
/// missing interior slice offsets everything beyond it).
///
/// `origin` describes the object that carries these references and shows up in
/// those messages.
#[allow(clippy::too_many_arguments)]
pub(super) fn decode_reference_images(
    backend: &Arc<dyn DicomBackend>,
    referenced_images: &[ReferencedImage],
    fallback_study_uid: &str,
    origin: &ReferenceOrigin,
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Option<DecodedRefImages> {
    let total_instances = referenced_images.len();
    let mut total_frames = 0usize;
    let mut retrieved = 0usize;
    let mut wl_sent = false;
    let mut spacing_sent = false;
    let mut iop_sent = false;
    let mut patient_position_sent = false;
    let mut modality_sent = false;
    let mut mr_sent = false;
    let mut native_ref_sent = false;
    let mut iop_for_origin: Option<[f32; 6]> = None;
    let mut ref_image_positions: HashMap<String, [f32; 3]> = HashMap::new();
    let mut ref_image_geometry: HashMap<String, SamplingGeometry> = HashMap::new();
    let mut frame_of_reference_uid: Option<String> = None;
    // Details of every image we had to skip; the first few are shown to the user,
    // all of them go to the log.
    let mut failures: Vec<String> = Vec::new();

    // Resolve every reference in one batch (plan-32 §4) so the backend's own
    // concurrency policy applies — on a DIMSE connection set to
    // `parallel_instance_get` that is `max_associations` retrievals in flight
    // instead of one, which is the whole point on a high-latency link.
    // References with no series UID can never be retrieved, so they are failed
    // here rather than taking a slot in the batch; `item_source[i]` maps
    // `items[i]` back to its `referenced_images` index because results arrive
    // out of order.
    let mut items: Vec<InstanceRef> = Vec::with_capacity(total_instances);
    let mut item_source: Vec<usize> = Vec::with_capacity(total_instances);
    for (fallback_order, img_ref) in referenced_images.iter().enumerate() {
        let study_uid = if img_ref.study_instance_uid.is_empty() {
            fallback_study_uid
        } else {
            img_ref.study_instance_uid.as_str()
        };
        if img_ref.series_instance_uid.is_empty() {
            failures.push(reference_failure_message(
                "resolve",
                img_ref,
                study_uid,
                origin,
                "Missing referenced SeriesInstanceUID",
            ));
            bump_retrieve_progress(tx, tab_id, &mut retrieved, total_instances);
            continue;
        }
        items.push(InstanceRef::new(
            study_uid,
            &img_ref.series_instance_uid,
            &img_ref.sop_instance_uid,
            &img_ref.sop_class_uid,
        ));
        item_source.push(fallback_order);
    }

    // Retrieval runs on the backend's worker threads; this callback (decode and
    // frame dispatch) runs on the calling thread, so decoding one instance
    // overlaps the fetches still in flight rather than stalling them.
    let batch = backend.get_instance_objects(&items, None, &mut |out| {
        let fallback_order = item_source[out.index];
        let img_ref = &referenced_images[fallback_order];
        let study_uid = if img_ref.study_instance_uid.is_empty() {
            fallback_study_uid
        } else {
            img_ref.study_instance_uid.as_str()
        };

        // Every failure below skips this one image and continues with the rest —
        // see the doc comment. The retrieve counter stays monotonic so the
        // progress readout still reaches its total.
        let img_obj = match out.object {
            Ok(o) => o,
            Err(e) => {
                failures.push(reference_failure_message(
                    "retrieve",
                    img_ref,
                    study_uid,
                    origin,
                    &e.to_string(),
                ));
                bump_retrieve_progress(tx, tab_id, &mut retrieved, total_instances);
                return;
            }
        };

        if frame_of_reference_uid.is_none() {
            frame_of_reference_uid = img_obj
                .element_opt(tags::FRAME_OF_REFERENCE_UID)
                .ok()
                .flatten()
                .and_then(|e| e.to_str().ok().map(|s| s.trim().to_owned()))
                .filter(|s| !s.is_empty());
        }

        let decoded = match decode_instance(img_obj) {
            Ok(d) => d,
            Err(e) => {
                failures.push(reference_failure_message(
                    "decode",
                    img_ref,
                    study_uid,
                    origin,
                    &e.to_string(),
                ));
                bump_retrieve_progress(tx, tab_id, &mut retrieved, total_instances);
                return;
            }
        };

        if !wl_sent && let Some((wc, ww)) = decoded.window {
            let _ = tx.send(TaskResult::SeriesViewerWl { tab_id, wc, ww });
            wl_sent = true;
        }
        if !spacing_sent && let Some(spacing_mm) = decoded.spacing_mm {
            let _ = tx.send(TaskResult::SeriesViewerSpacing { tab_id, spacing_mm });
            spacing_sent = true;
        }
        if !iop_sent && let Some(iop) = decoded.iop {
            let _ = tx.send(TaskResult::SeriesViewerIop { tab_id, iop });
            iop_for_origin = Some(iop);
            iop_sent = true;
        }
        if !patient_position_sent && let Some(p) = decoded.patient_position {
            let _ = tx.send(TaskResult::SeriesViewerPatientPosition {
                tab_id,
                patient_position: p,
            });
            patient_position_sent = true;
        }
        if !modality_sent && let Some(m) = decoded.modality.clone() {
            let _ = tx.send(TaskResult::SeriesViewerModality {
                tab_id,
                modality: m,
            });
            modality_sent = true;
        }
        if !mr_sent && let Some(mr) = decoded.mr {
            let _ = tx.send(TaskResult::SeriesViewerMrAcquisition { tab_id, mr });
            mr_sent = true;
        }

        if !native_ref_sent && !img_ref.sop_instance_uid.is_empty() {
            let _ = tx.send(TaskResult::SeriesViewerNativeRef {
                tab_id,
                instance: InstanceRef::new(
                    study_uid,
                    &img_ref.series_instance_uid,
                    &img_ref.sop_instance_uid,
                    &img_ref.sop_class_uid,
                ),
                modality: decoded.modality.clone().unwrap_or_default(),
                frame_of_reference_uid: decoded.frame_of_reference_uid.clone(),
            });
            native_ref_sent = true;
        }

        if let Some(pos) = first_gray_image_position(&decoded.frames) {
            ref_image_positions.insert(img_ref.sop_instance_uid.clone(), pos);
        }

        ref_image_geometry.insert(
            img_ref.sop_instance_uid.clone(),
            SamplingGeometry {
                source: SamplingGeometrySource::ReferencedImage,
                image_orientation: decoded.iop,
                image_position: first_gray_image_position(&decoded.frames),
                pixel_spacing: decoded.spacing_mm.map(|(_, row, col)| (row, col)),
                slice_spacing: decoded.spacing_mm.map(|(slice, _, _)| slice),
            },
        );

        let instance_order = if decoded.instance_number > 0 {
            decoded.instance_number as usize
        } else {
            fallback_order
        };

        let frame_sop_uid = img_ref.sop_instance_uid.clone();
        for (frame_in_instance, frame) in decoded.frames.into_iter().enumerate() {
            total_frames += 1;
            let _ = tx.send(TaskResult::SeriesViewerFrame {
                tab_id,
                instance_order,
                frame_in_instance,
                frame,
                sop_uid: frame_sop_uid.clone(),
            });
        }

        bump_retrieve_progress(tx, tab_id, &mut retrieved, total_instances);
        ctx.request_repaint();
    });
    if let Err(e) = batch {
        error!("[decode_reference_images] batch retrieval failed: {e}");
    }

    for failure in &failures {
        error!("[decode_reference_images] {}", failure.replace('\n', " | "));
    }

    if total_frames == 0 {
        let mut error = format!(
            "None of the {total_instances} referenced images could be loaded — \
             the referenced image set contains no decodable frames."
        );
        if let Some(first) = failures.first() {
            error.push_str("\n\n");
            error.push_str(first);
        }
        let _ = tx.send(TaskResult::SeriesViewerError { tab_id, error });
        ctx.request_repaint();
        return None;
    }

    if !failures.is_empty() {
        let _ = tx.send(TaskResult::SeriesViewerWarning {
            tab_id,
            message: skipped_images_warning(
                &failures,
                total_instances,
                &ref_image_positions,
                iop_for_origin,
            ),
        });
        ctx.request_repaint();
    }

    let origin_mm = choose_origin_mm(referenced_images, &ref_image_positions, iop_for_origin)
        .unwrap_or([0.0, 0.0, 0.0]);

    Some(DecodedRefImages {
        ref_image_geometry,
        origin_mm,
        total_frames,
        frame_of_reference_uid,
    })
}

pub(crate) fn parse_rtstruct(obj: &DefaultDicomObject) -> ParsedRtStruct {
    parse_rtstruct_with(obj, false)
}

/// Like [`parse_rtstruct`], but keeps contours without a Contour Image
/// Sequence: the RTSTRUCT → SEG conversion (plan-75 §2.4) places them on
/// a slice by distance instead.
pub(crate) fn parse_rtstruct_keeping_unreferenced(obj: &DefaultDicomObject) -> ParsedRtStruct {
    parse_rtstruct_with(obj, true)
}

fn parse_rtstruct_with(obj: &DefaultDicomObject, keep_unreferenced: bool) -> ParsedRtStruct {
    let referenced_images = parse_referenced_images(obj);
    let sampling_geometry = parse_sampling_geometry(obj);
    let roi_name_map = parse_roi_name_map(obj);
    let roi_type_map = parse_roi_type_map(obj);
    let allow_unreferenced_contours =
        keep_unreferenced || sampling_geometry.is_some() || has_roi_level_source_pixel_planes(obj);
    let structures = parse_structures(
        obj,
        &roi_name_map,
        &roi_type_map,
        sampling_geometry,
        allow_unreferenced_contours,
    );
    let ss_label = obj
        .element_opt(tags::STRUCTURE_SET_LABEL)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    let sop_uid = prim_str(obj, tags::SOP_INSTANCE_UID);
    let frame_of_reference_uid = sequence(obj, tags::REFERENCED_FRAME_OF_REFERENCE_SEQUENCE)
        .first()
        .map(|item| prim_str(item, tags::FRAME_OF_REFERENCE_UID))
        .unwrap_or_default();

    ParsedRtStruct {
        referenced_images,
        structures,
        ss_label,
        sop_uid,
        frame_of_reference_uid,
    }
}

/// Reconstruct `Structure3D`s from an RTSTRUCT object alone — no backend, no CT
/// volume, no origin shift (contours stay in absolute patient LPS). Used by the
/// attribute editor's ROI 3D preview, where only the RTSTRUCT file is loaded.
///
/// Unlike [`materialize_structures`], this never drops contours for missing
/// image references: when an ROI carries no embedded sampling geometry (classic
/// axial RTSTRUCTs that would derive it from the referenced CT), a default axial
/// geometry is synthesized from the contour points so the mesh pipeline can
/// still reconstruct a surface.
pub(crate) fn structures_from_rtstruct_standalone(obj: &DefaultDicomObject) -> Vec<Structure3D> {
    let parsed = parse_rtstruct(obj);
    let source = StructureSource {
        modality: "RTSTRUCT".to_owned(),
        label: parsed.ss_label.clone(),
        key: parsed.sop_uid.clone(),
    };

    let mut out = Vec::new();
    for st in parsed.structures {
        let mut contours: Vec<Vec<[f32; 3]>> = Vec::new();
        let mut contour_sampling: Vec<ContourSamplingMetadata> = Vec::new();
        for c in st.contours {
            if c.points_patient_mm.len() < 3 {
                continue;
            }
            contour_sampling.push(ContourSamplingMetadata {
                referenced_sop_instance_uid: (!c.ref_sop_instance_uid.is_empty())
                    .then(|| c.ref_sop_instance_uid.clone()),
                sampling_geometry: c.sampling_geometry.clone(),
                plane_offset_mm: None,
                geometric_type: c.geometric_type,
            });
            contours.push(c.points_patient_mm);
        }
        if contours.is_empty() {
            continue;
        }

        let sampling_geometry = st
            .sampling_geometry
            .clone()
            .or_else(|| synthesize_axial_sampling_geometry(&contours));

        out.push(Structure3D {
            name: st.name,
            interpreted_type: st.interpreted_type,
            roi_number: st.roi_number,
            color: st.color,
            visible: true,
            geometry: StructureGeometry::Contours(ContourGeometry {
                sampling_geometry,
                contours,
                contour_sampling,
            }),
            source: source.clone(),
        });
    }
    out
}

/// Synthesize an axial `SamplingGeometry` from a stack of contours: identity
/// (axial) orientation, image position at the first contour point, unit pixel
/// spacing, and slice spacing from the median gap between distinct contour z
/// values. Mirrors the geometry the mesh unit tests feed `build_structure_mesh`.
fn synthesize_axial_sampling_geometry(contours: &[Vec<[f32; 3]>]) -> Option<SamplingGeometry> {
    let first_point = *contours.iter().find_map(|c| c.first())?;

    let mut zs: Vec<f32> = contours
        .iter()
        .filter_map(|c| c.first().map(|p| p[2]))
        .collect();
    zs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut gaps: Vec<f32> = zs
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .filter(|g| *g > 1e-3)
        .collect();
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let slice_spacing = gaps.get(gaps.len() / 2).copied().unwrap_or(1.0).max(0.1);

    Some(SamplingGeometry {
        source: SamplingGeometrySource::SourcePixelPlanes,
        image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        image_position: Some(first_point),
        pixel_spacing: Some((1.0, 1.0)),
        slice_spacing: Some(slice_spacing),
    })
}

fn parse_sampling_geometry(obj: &DefaultDicomObject) -> Option<SamplingGeometry> {
    // Global fallback: only read top-level SPPC from the RTSTRUCT root item.
    // ROI-level SPPC is parsed per structure and should not be collapsed into
    // a single global value.
    parse_sampling_geometry_from_item(obj)
}

fn parse_sampling_geometry_from_item(item_with_seq: &InMemDicomObject) -> Option<SamplingGeometry> {
    let elem = item_with_seq
        .element(tags::SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQUENCE)
        .ok()?;
    let DicomValue::Sequence(seq) = elem.value() else {
        return None;
    };
    let item = seq.items().first()?;

    let image_orientation = item
        .element(tags::IMAGE_ORIENTATION_PATIENT)
        .ok()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some([
                v.first()?.trim().parse::<f32>().ok()?,
                v.get(1)?.trim().parse::<f32>().ok()?,
                v.get(2)?.trim().parse::<f32>().ok()?,
                v.get(3)?.trim().parse::<f32>().ok()?,
                v.get(4)?.trim().parse::<f32>().ok()?,
                v.get(5)?.trim().parse::<f32>().ok()?,
            ])
        });

    let image_position = item
        .element(tags::IMAGE_POSITION_PATIENT)
        .ok()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some([
                v.first()?.trim().parse::<f32>().ok()?,
                v.get(1)?.trim().parse::<f32>().ok()?,
                v.get(2)?.trim().parse::<f32>().ok()?,
            ])
        });

    let pixel_spacing = item
        .element(tags::PIXEL_SPACING)
        .ok()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some((
                v.first()?.trim().parse::<f32>().ok()?,
                v.get(1)?.trim().parse::<f32>().ok()?,
            ))
        });

    // A magnitude: some scanners write a negative spacing.
    let slice_spacing = item
        .element(tags::SPACING_BETWEEN_SLICES)
        .ok()
        .and_then(|e| e.to_float32().ok())
        .map(f32::abs)
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            item.element(tags::SLICE_THICKNESS)
                .ok()
                .and_then(|e| e.to_float32().ok())
        });

    Some(SamplingGeometry {
        source: SamplingGeometrySource::SourcePixelPlanes,
        image_orientation,
        image_position,
        pixel_spacing,
        slice_spacing,
    })
}

fn has_roi_level_source_pixel_planes(obj: &DefaultDicomObject) -> bool {
    let Ok(roi_contour_elem) = obj.element(tags::ROI_CONTOUR_SEQUENCE) else {
        return false;
    };
    let DicomValue::Sequence(roi_contour_seq) = roi_contour_elem.value() else {
        return false;
    };

    roi_contour_seq.items().iter().any(|roi_item| {
        roi_item
            .element(tags::SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQUENCE)
            .ok()
            .is_some()
    })
}

/// The images the structure set references, in sequence order, each once. Also
/// what the RT Bundles scan caches as `RtStructInfo::referenced_images`, so the
/// two lists compare equal for the same object.
pub(crate) fn parse_referenced_images(obj: &InMemDicomObject) -> Vec<ReferencedImage> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let Ok(fof_elem) = obj.element(tags::REFERENCED_FRAME_OF_REFERENCE_SEQUENCE) else {
        return out;
    };
    let DicomValue::Sequence(fof_seq) = fof_elem.value() else {
        return out;
    };

    for fof_item in fof_seq.items() {
        let Ok(study_elem) = fof_item.element(tags::RT_REFERENCED_STUDY_SEQUENCE) else {
            continue;
        };
        let DicomValue::Sequence(study_seq) = study_elem.value() else {
            continue;
        };

        for study_item in study_seq.items() {
            let study_instance_uid = prim_str(study_item, tags::REFERENCED_SOP_INSTANCE_UID);

            let Ok(series_elem) = study_item.element(tags::RT_REFERENCED_SERIES_SEQUENCE) else {
                continue;
            };
            let DicomValue::Sequence(series_seq) = series_elem.value() else {
                continue;
            };

            for series_item in series_seq.items() {
                let series_instance_uid = prim_str(series_item, tags::SERIES_INSTANCE_UID);

                let Ok(contour_img_elem) = series_item.element(tags::CONTOUR_IMAGE_SEQUENCE) else {
                    continue;
                };
                let DicomValue::Sequence(contour_img_seq) = contour_img_elem.value() else {
                    continue;
                };

                for img_item in contour_img_seq.items() {
                    let sop_instance_uid = prim_str(img_item, tags::REFERENCED_SOP_INSTANCE_UID);
                    if sop_instance_uid.is_empty() || !seen.insert(sop_instance_uid.clone()) {
                        continue;
                    }
                    let sop_class_uid = prim_str(img_item, tags::REFERENCED_SOP_CLASS_UID);
                    out.push(ReferencedImage {
                        sop_instance_uid,
                        sop_class_uid,
                        study_instance_uid: study_instance_uid.clone(),
                        series_instance_uid: series_instance_uid.clone(),
                    });
                }
            }
        }
    }

    out
}

/// What the RT bundle tree shows inside a structure set (plan-72): every ROI
/// of the Structure Set ROI Sequence, in its order, with its interpreted type
/// (RT ROI Observations) and display colour (ROI Contour Sequence).
///
/// The types sort after the contours, so this needs a read through
/// (3006,0080) — `TAG_STOP_RTSTRUCT` in the bundle sweep, or the whole object.
/// An ROI the other sequences do not mention keeps an empty type and no colour.
pub(crate) fn struct_detail(obj: &InMemDicomObject) -> RtStructDetail {
    let types = parse_roi_type_map(obj);
    let colors: HashMap<i32, [u8; 3]> = sequence(obj, tags::ROI_CONTOUR_SEQUENCE)
        .iter()
        .filter_map(|item| {
            let n = prim_str(item, tags::REFERENCED_ROI_NUMBER)
                .parse::<i32>()
                .ok()?;
            let c = parse_roi_color(item)?;
            Some((n, [c.r(), c.g(), c.b()]))
        })
        .collect();
    let rois = sequence(obj, tags::STRUCTURE_SET_ROI_SEQUENCE)
        .iter()
        .filter_map(|item| {
            let number = prim_str(item, tags::ROI_NUMBER).parse::<i32>().ok()?;
            Some(RoiSummary {
                number,
                name: prim_str(item, tags::ROI_NAME),
                interpreted_type: types.get(&number).cloned().unwrap_or_default(),
                color: colors.get(&number).copied(),
                generation_algorithm: prim_str(item, tags::ROI_GENERATION_ALGORITHM),
            })
        })
        .collect();
    RtStructDetail { rois }
}

/// The items of a sequence, or none.
fn sequence(obj: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    match obj.element(tag).map(|e| e.value()) {
        Ok(DicomValue::Sequence(seq)) => seq.items(),
        _ => &[],
    }
}

fn parse_roi_name_map(obj: &InMemDicomObject) -> HashMap<i32, String> {
    let mut map = HashMap::new();

    let Ok(roi_elem) = obj.element(tags::STRUCTURE_SET_ROI_SEQUENCE) else {
        return map;
    };
    let DicomValue::Sequence(roi_seq) = roi_elem.value() else {
        return map;
    };

    for roi_item in roi_seq.items() {
        let roi_number = prim_str(roi_item, tags::ROI_NUMBER).parse::<i32>().ok();
        let roi_name = prim_str(roi_item, tags::ROI_NAME);
        if let Some(n) = roi_number {
            map.insert(n, roi_name);
        }
    }

    map
}

fn parse_roi_type_map(obj: &InMemDicomObject) -> HashMap<i32, String> {
    let mut map = HashMap::new();

    let Ok(obs_elem) = obj.element(tags::RTROI_OBSERVATIONS_SEQUENCE) else {
        return map;
    };
    let DicomValue::Sequence(obs_seq) = obs_elem.value() else {
        return map;
    };

    for obs_item in obs_seq.items() {
        let roi_number = prim_str(obs_item, tags::REFERENCED_ROI_NUMBER)
            .parse::<i32>()
            .ok();
        let roi_type = prim_str(obs_item, tags::RTROI_INTERPRETED_TYPE);
        if let Some(n) = roi_number {
            map.insert(n, roi_type);
        }
    }

    map
}

fn parse_structures(
    obj: &DefaultDicomObject,
    roi_name_map: &HashMap<i32, String>,
    roi_type_map: &HashMap<i32, String>,
    fallback_sampling_geometry: Option<SamplingGeometry>,
    allow_unreferenced_contours: bool,
) -> Vec<ParsedStructure> {
    let mut out = Vec::new();

    let Ok(roi_contour_elem) = obj.element(tags::ROI_CONTOUR_SEQUENCE) else {
        return out;
    };
    let DicomValue::Sequence(roi_contour_seq) = roi_contour_elem.value() else {
        return out;
    };

    for roi_item in roi_contour_seq.items() {
        let roi_number = prim_str(roi_item, tags::REFERENCED_ROI_NUMBER)
            .parse::<i32>()
            .unwrap_or(-1);
        let name = roi_name_map
            .get(&roi_number)
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if roi_number >= 0 {
                    format!("ROI {roi_number}")
                } else {
                    "ROI".to_owned()
                }
            });
        let interpreted_type = roi_type_map.get(&roi_number).cloned().unwrap_or_default();

        let roi_label = if interpreted_type.is_empty() {
            format!("{} (ROI #{roi_number})", name)
        } else {
            format!("{} [{}] (ROI #{roi_number})", name, interpreted_type)
        };

        let color = parse_roi_color(roi_item).unwrap_or(Color32::from_rgb(255, 220, 0));
        let roi_sampling_geometry = parse_sampling_geometry_from_item(roi_item)
            .or_else(|| fallback_sampling_geometry.clone());

        let Ok(contour_elem) = roi_item.element(tags::CONTOUR_SEQUENCE) else {
            warn!("RTSTRUCT: skipping {roi_label}: missing ContourSequence (3006,0040)");
            continue;
        };
        let DicomValue::Sequence(contour_seq) = contour_elem.value() else {
            warn!("RTSTRUCT: skipping {roi_label}: ContourSequence is not a sequence");
            continue;
        };

        let mut contours = Vec::new();
        let mut skipped_missing_ref = 0usize;
        let mut skipped_too_short = 0usize;
        let allow_missing_ref_for_roi = allow_unreferenced_contours
            || roi_item
                .element(tags::SOURCE_PIXEL_PLANES_CHARACTERISTICS_SEQUENCE)
                .ok()
                .is_some();
        for contour_item in contour_seq.items() {
            let contour_sampling_geometry = parse_sampling_geometry_from_item(contour_item);
            let ref_sop_instance_uid = parse_contour_ref_sop(contour_item);
            if ref_sop_instance_uid.is_empty()
                && !allow_missing_ref_for_roi
                && contour_sampling_geometry.is_none()
            {
                skipped_missing_ref += 1;
                continue;
            }

            let points_patient_mm = parse_contour_points(contour_item);
            if points_patient_mm.len() < 2 {
                skipped_too_short += 1;
                continue;
            }

            let geometric_type = parse_contour_geometric_type(contour_item, &roi_label);
            contours.push(ParsedContour {
                ref_sop_instance_uid,
                sampling_geometry: contour_sampling_geometry,
                geometric_type,
                points_patient_mm,
            });
        }

        // PS3.3 C.8.8.6: if any contour of an ROI is CLOSEDPLANAR_XOR, all must
        // be. Closed contours are XOR-combined either way, so a mix changes
        // nothing downstream — it is only reported.
        let has_xor = contours
            .iter()
            .any(|c| c.geometric_type == ContourGeometricType::ClosedPlanarXor);
        if has_xor
            && contours
                .iter()
                .any(|c| c.geometric_type != ContourGeometricType::ClosedPlanarXor)
        {
            warn!(
                "RTSTRUCT: {roi_label} mixes CLOSEDPLANAR_XOR with other Contour Geometric                  Types; closed contours are XOR-combined regardless"
            );
        }

        if !contours.is_empty() {
            out.push(ParsedStructure {
                name,
                interpreted_type,
                roi_number: (roi_number >= 0).then_some(roi_number),
                color,
                sampling_geometry: roi_sampling_geometry,
                contours,
            });
        } else {
            let total = contour_seq.items().len();
            warn!(
                "RTSTRUCT: dropping {roi_label}: no usable contours (total={total}, missing_ref={skipped_missing_ref}, too_short={skipped_too_short})"
            );
        }
    }

    out
}

fn parse_contour_ref_sop(contour_item: &InMemDicomObject) -> String {
    let Ok(img_elem) = contour_item.element(tags::CONTOUR_IMAGE_SEQUENCE) else {
        return String::new();
    };
    let DicomValue::Sequence(img_seq) = img_elem.value() else {
        return String::new();
    };
    let Some(first_item) = img_seq.items().first() else {
        return String::new();
    };
    prim_str(first_item, tags::REFERENCED_SOP_INSTANCE_UID)
}

/// Contour Geometric Type (3006,0042), leniently: missing or unknown values
/// count as `CLOSED_PLANAR`.
fn parse_contour_geometric_type(
    contour_item: &InMemDicomObject,
    roi_label: &str,
) -> ContourGeometricType {
    let value = prim_str(contour_item, tags::CONTOUR_GEOMETRIC_TYPE);
    if value.is_empty() {
        return ContourGeometricType::ClosedPlanar;
    }
    ContourGeometricType::from_dicom(&value).unwrap_or_else(|| {
        debug!(
            "RTSTRUCT: {roi_label}: unknown Contour Geometric Type '{value}', treated as CLOSED_PLANAR"
        );
        ContourGeometricType::ClosedPlanar
    })
}

fn parse_contour_points(contour_item: &InMemDicomObject) -> Vec<[f32; 3]> {
    let mut out = Vec::new();
    let Ok(elem) = contour_item.element(tags::CONTOUR_DATA) else {
        return out;
    };

    let values: Vec<f32> = elem
        .strings()
        .ok()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    for chunk in values.chunks_exact(3) {
        out.push([chunk[0], chunk[1], chunk[2]]);
    }

    out
}

fn parse_roi_color(roi_item: &InMemDicomObject) -> Option<Color32> {
    let elem = roi_item.element(tags::ROI_DISPLAY_COLOR).ok()?;
    let vals: Vec<u8> = elem
        .strings()
        .ok()?
        .iter()
        .filter_map(|s| s.trim().parse::<i32>().ok())
        .map(|v| v.clamp(0, 255) as u8)
        .collect();

    if vals.len() >= 3 {
        Some(Color32::from_rgb(vals[0], vals[1], vals[2]))
    } else {
        None
    }
}

fn first_gray_image_position(frames: &[crate::model::RawFrame]) -> Option<[f32; 3]> {
    for frame in frames {
        if let crate::model::RawFrame::Gray {
            image_position: Some(pos),
            ..
        } = frame
        {
            return Some(*pos);
        }
    }
    None
}

fn choose_origin_mm(
    refs: &[ReferencedImage],
    image_positions: &HashMap<String, [f32; 3]>,
    iop: Option<[f32; 6]>,
) -> Option<[f32; 3]> {
    let first_in_order = refs
        .iter()
        .find_map(|r| image_positions.get(&r.sop_instance_uid).copied());

    let Some(normal) = iop.map(slice_normal_from_iop) else {
        return first_in_order;
    };

    image_positions
        .values()
        .copied()
        .min_by(|a, b| {
            let ta = a[0] * normal[0] + a[1] * normal[1] + a[2] * normal[2];
            let tb = b[0] * normal[0] + b[1] * normal[1] + b[2] * normal[2];
            ta.partial_cmp(&tb).unwrap_or(std::cmp::Ordering::Equal)
        })
        .or(first_in_order)
}

fn slice_normal_from_iop(iop: [f32; 6]) -> [f32; 3] {
    let r = [iop[0], iop[1], iop[2]];
    let c = [iop[3], iop[4], iop[5]];
    [
        r[1] * c[2] - r[2] * c[1],
        r[2] * c[0] - r[0] * c[2],
        r[0] * c[1] - r[1] * c[0],
    ]
}

pub(super) fn materialize_structures(
    parsed: Vec<ParsedStructure>,
    image_geometry_by_sop: &HashMap<String, SamplingGeometry>,
    origin_mm: [f32; 3],
    source: &StructureSource,
) -> Vec<Structure3D> {
    let mut out = Vec::new();

    for structure in parsed {
        let mut sampling_geometry = structure
            .sampling_geometry
            .clone()
            .map(|geometry| shift_sampling_geometry(geometry, origin_mm));
        if sampling_geometry.is_none() {
            sampling_geometry = structure
                .contours
                .iter()
                .filter_map(|contour| {
                    image_geometry_by_sop
                        .get(&contour.ref_sop_instance_uid)
                        .cloned()
                })
                .next()
                .map(|geometry| shift_sampling_geometry(geometry, origin_mm));
        }
        let has_sampling_geometry = sampling_geometry.is_some();
        let structure_label = if structure.interpreted_type.is_empty() {
            structure.name.clone()
        } else {
            format!("{} [{}]", structure.name, structure.interpreted_type)
        };
        let mut contours_local = Vec::new();
        let mut contour_sampling = Vec::new();
        let mut skipped_unresolved_ref = 0usize;
        for contour in structure.contours {
            // For BRTO-II we require a per-contour image reference and only keep
            // contours whose referenced image was actually loaded. HDSS allows
            // missing/unresolved per-contour references when Source Pixel Planes
            // are present (geometry comes from source planes, not image refs).
            if !has_sampling_geometry
                && contour.sampling_geometry.is_none()
                && !contour.ref_sop_instance_uid.is_empty()
                && !image_geometry_by_sop.contains_key(&contour.ref_sop_instance_uid)
            {
                skipped_unresolved_ref += 1;
                continue;
            }

            let contour_geometry = contour
                .sampling_geometry
                .clone()
                .map(|geometry| shift_sampling_geometry(geometry, origin_mm));

            let pts: Vec<[f32; 3]> = contour
                .points_patient_mm
                .into_iter()
                .map(|p| {
                    [
                        p[0] - origin_mm[0],
                        p[1] - origin_mm[1],
                        p[2] - origin_mm[2],
                    ]
                })
                .collect();

            if !pts.is_empty() {
                let plane_offset_mm = contour_geometry
                    .as_ref()
                    .or(sampling_geometry.as_ref())
                    .and_then(|geometry| compute_plane_offset_mm(&pts, geometry));
                contours_local.push(pts);
                contour_sampling.push(ContourSamplingMetadata {
                    referenced_sop_instance_uid: if contour.ref_sop_instance_uid.is_empty() {
                        None
                    } else {
                        Some(contour.ref_sop_instance_uid)
                    },
                    sampling_geometry: contour_geometry,
                    plane_offset_mm,
                    geometric_type: contour.geometric_type,
                });
            }
        }

        if !contours_local.is_empty() {
            out.push(Structure3D {
                name: structure.name,
                interpreted_type: structure.interpreted_type,
                roi_number: structure.roi_number,
                color: structure.color,
                visible: true,
                geometry: StructureGeometry::Contours(ContourGeometry {
                    sampling_geometry,
                    contours: contours_local,
                    contour_sampling,
                }),
                source: source.clone(),
            });
        } else {
            warn!(
                "RTSTRUCT: dropping {structure_label}: all contours were filtered out (unresolved_ref={skipped_unresolved_ref}, has_sampling_geometry={has_sampling_geometry})"
            );
        }
    }

    out
}

fn shift_sampling_geometry(
    mut geometry: SamplingGeometry,
    origin_mm: [f32; 3],
) -> SamplingGeometry {
    if let Some(pos) = geometry.image_position.as_mut() {
        pos[0] -= origin_mm[0];
        pos[1] -= origin_mm[1];
        pos[2] -= origin_mm[2];
    }
    geometry
}

fn compute_plane_offset_mm(points: &[[f32; 3]], geometry: &SamplingGeometry) -> Option<f32> {
    let ipp = geometry.image_position?;
    let iop = geometry.image_orientation?;
    if points.is_empty() {
        return None;
    }

    let normal = slice_normal_from_iop(iop);
    let normal_len = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
    if normal_len <= f32::EPSILON {
        return None;
    }
    let unit_normal = [
        normal[0] / normal_len,
        normal[1] / normal_len,
        normal[2] / normal_len,
    ];

    let sum = points.iter().fold(0.0f32, |acc, point| {
        acc + ((point[0] - ipp[0]) * unit_normal[0]
            + (point[1] - ipp[1]) * unit_normal[1]
            + (point[2] - ipp[2]) * unit_normal[2])
    });
    Some(sum / points.len() as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Loading images alongside the structure set ──────────────────────────

    use crate::backend::BackendError;
    use dicom_core::{DataElement, PrimitiveValue, VR, value::DataSetSequence};
    use std::sync::Mutex;

    const CT_CLASS: &str = "1.2.840.10008.5.1.4.1.1.2";
    const RTSTRUCT_CLASS: &str = "1.2.840.10008.5.1.4.1.1.481.3";
    const STUDY: &str = "1.2.3.study";
    const CT_SERIES: &str = "1.2.3.ct";
    const SS_SERIES: &str = "1.2.3.ss_series";
    const SS_SOP: &str = "1.2.3.ss";

    fn elem(tag: Tag, vr: VR, value: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, vr, value)
    }

    fn us(tag: Tag, value: u16) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, VR::US, PrimitiveValue::from(value))
    }

    fn sq(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
        DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        )
    }

    /// Plan-77 phase 4: pinned before `parse_referenced_images` moves to
    /// `dicomhelper::rt`.
    #[test]
    fn referenced_images_are_read_in_order_each_once_with_their_study_and_series() {
        let image = |sop: &str| {
            InMemDicomObject::from_element_iter([
                elem(tags::REFERENCED_SOP_CLASS_UID, VR::UI, CT_CLASS),
                elem(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, sop),
            ])
        };
        let series = |uid: &str, sops: &[&str]| {
            InMemDicomObject::from_element_iter([
                elem(tags::SERIES_INSTANCE_UID, VR::UI, uid),
                sq(
                    tags::CONTOUR_IMAGE_SEQUENCE,
                    sops.iter().map(|s| image(s)).collect(),
                ),
            ])
        };
        let study = InMemDicomObject::from_element_iter([
            elem(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, STUDY),
            sq(
                tags::RT_REFERENCED_SERIES_SEQUENCE,
                vec![
                    series(CT_SERIES, &["ct.2", "ct.1", "ct.2"]),
                    series("other", &["x.1", ""]),
                ],
            ),
        ]);
        let frame = InMemDicomObject::from_element_iter([sq(
            tags::RT_REFERENCED_STUDY_SEQUENCE,
            vec![study],
        )]);
        let obj = InMemDicomObject::from_element_iter([sq(
            tags::REFERENCED_FRAME_OF_REFERENCE_SEQUENCE,
            vec![frame],
        )]);

        let refs = parse_referenced_images(&obj);
        let got: Vec<(&str, &str, &str, &str)> = refs
            .iter()
            .map(|r| {
                (
                    r.study_instance_uid.as_str(),
                    r.series_instance_uid.as_str(),
                    r.sop_instance_uid.as_str(),
                    r.sop_class_uid.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (STUDY, CT_SERIES, "ct.2", CT_CLASS),
                (STUDY, CT_SERIES, "ct.1", CT_CLASS),
                (STUDY, "other", "x.1", CT_CLASS),
            ],
            "sequence order, duplicates and empty UIDs dropped"
        );
        assert!(parse_referenced_images(&InMemDicomObject::new_empty()).is_empty());
    }

    fn with_meta(obj: InMemDicomObject, class: &str, sop: &str) -> DefaultDicomObject {
        let meta = dicom_object::FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(class)
            .media_storage_sop_instance_uid(sop)
            .transfer_syntax("1.2.840.10008.1.2.1")
            .build()
            .unwrap();
        obj.with_exact_meta(meta)
    }

    /// A decodable 2×2 CT slice.
    fn ct_slice(sop: &str, instance_number: u16) -> DefaultDicomObject {
        let obj = InMemDicomObject::from_element_iter([
            elem(tags::SOP_CLASS_UID, VR::UI, CT_CLASS),
            elem(tags::SOP_INSTANCE_UID, VR::UI, sop),
            elem(tags::MODALITY, VR::CS, "CT"),
            elem(tags::INSTANCE_NUMBER, VR::IS, &instance_number.to_string()),
            us(tags::SAMPLES_PER_PIXEL, 1),
            elem(tags::PHOTOMETRIC_INTERPRETATION, VR::CS, "MONOCHROME2"),
            us(tags::ROWS, 2),
            us(tags::COLUMNS, 2),
            us(tags::BITS_ALLOCATED, 16),
            us(tags::BITS_STORED, 16),
            us(tags::HIGH_BIT, 15),
            us(tags::PIXEL_REPRESENTATION, 0),
            DataElement::new(tags::PIXEL_DATA, VR::OW, PrimitiveValue::from(vec![0u8; 8])),
        ]);
        with_meta(obj, CT_CLASS, sop)
    }

    /// An RTSTRUCT without ROIs whose reference sequence lists `images`.
    fn rtstruct(images: &[&str]) -> DefaultDicomObject {
        let contour_images = images
            .iter()
            .map(|sop| {
                InMemDicomObject::from_element_iter([
                    elem(tags::REFERENCED_SOP_CLASS_UID, VR::UI, CT_CLASS),
                    elem(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, sop),
                ])
            })
            .collect();
        let series = InMemDicomObject::from_element_iter([
            elem(tags::SERIES_INSTANCE_UID, VR::UI, CT_SERIES),
            sq(tags::CONTOUR_IMAGE_SEQUENCE, contour_images),
        ]);
        let study = InMemDicomObject::from_element_iter([
            elem(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, STUDY),
            sq(tags::RT_REFERENCED_SERIES_SEQUENCE, vec![series]),
        ]);
        let frame_of_ref = InMemDicomObject::from_element_iter([sq(
            tags::RT_REFERENCED_STUDY_SEQUENCE,
            vec![study],
        )]);
        let obj = InMemDicomObject::from_element_iter([
            elem(tags::SOP_INSTANCE_UID, VR::UI, SS_SOP),
            elem(tags::STRUCTURE_SET_LABEL, VR::SH, "SS"),
            sq(
                tags::REFERENCED_FRAME_OF_REFERENCE_SEQUENCE,
                vec![frame_of_ref],
            ),
        ]);
        with_meta(obj, RTSTRUCT_CLASS, SS_SOP)
    }

    /// What the RT Bundles scan would have cached, listing `images`.
    fn cached_info(images: &[&str]) -> RtStructInfo {
        RtStructInfo {
            sop_uid: SS_SOP.to_owned(),
            study_uid: STUDY.to_owned(),
            series_uid: SS_SERIES.to_owned(),
            sop_class_uid: RTSTRUCT_CLASS.to_owned(),
            ss_label: "SS".to_owned(),
            num_rois: 0,
            ss_date: String::new(),
            ss_time: String::new(),
            referenced_images: images
                .iter()
                .map(|sop| RtImageRef {
                    study_uid: STUDY.to_owned(),
                    series_uid: CT_SERIES.to_owned(),
                    sop_uid: (*sop).to_owned(),
                    sop_class_uid: CT_CLASS.to_owned(),
                })
                .collect(),
        }
    }

    /// Serves in-memory objects by SOP Instance UID and records every retrieval.
    struct FakeArchive {
        objects: HashMap<String, DefaultDicomObject>,
        fetched: Mutex<Vec<String>>,
    }

    impl FakeArchive {
        fn new(objects: Vec<(&str, DefaultDicomObject)>) -> Arc<Self> {
            Arc::new(Self {
                objects: objects
                    .into_iter()
                    .map(|(sop, obj)| (sop.to_owned(), obj))
                    .collect(),
                fetched: Mutex::new(Vec::new()),
            })
        }

        fn fetched(&self) -> Vec<String> {
            self.fetched.lock().unwrap().clone()
        }
    }

    impl DicomBackend for FakeArchive {
        fn name(&self) -> &str {
            "fake"
        }
        fn query_studies(
            &self,
            _: &crate::backend::StudyQuery,
        ) -> Result<Vec<crate::backend::Patient>, BackendError> {
            Ok(Vec::new())
        }
        fn query_series(&self, _: &str) -> Result<Vec<crate::backend::Series>, BackendError> {
            Ok(Vec::new())
        }
        fn query_instances(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Vec<crate::backend::Instance>, BackendError> {
            Ok(Vec::new())
        }
        fn get_instance_object(
            &self,
            _: &str,
            _: &str,
            sop_uid: &str,
            _: &str,
        ) -> Result<DefaultDicomObject, BackendError> {
            self.fetched.lock().unwrap().push(sop_uid.to_owned());
            self.objects
                .get(sop_uid)
                .cloned()
                .ok_or_else(|| BackendError(format!("no instance {sop_uid}")))
        }
        fn store_instance(&self, _: &std::path::Path) -> Result<(), BackendError> {
            Ok(())
        }
        fn store_instance_object(&self, _: &DefaultDicomObject) -> Result<(), BackendError> {
            Ok(())
        }
    }

    /// What a load sent to its tab, reduced to what these tests check.
    #[derive(Debug, Default)]
    struct Sent {
        /// SOP UIDs of the frames, sorted.
        frames: Vec<String>,
        structures: bool,
        done: bool,
        error: Option<String>,
        /// "done" and "structures", in the order they were sent.
        order: Vec<&'static str>,
    }

    fn run_load(archive: &Arc<FakeArchive>, cached: Option<RtStructInfo>) -> Sent {
        let (tx, rx) = mpsc::channel();
        let backend: Arc<dyn DicomBackend> = archive.clone();
        load_rtstruct_into_mpr(
            backend,
            InstanceRef::new(STUDY, SS_SERIES, SS_SOP, RTSTRUCT_CLASS),
            cached,
            TabId::for_test(0),
            tx,
            egui::Context::default(),
        );
        let mut sent = Sent::default();
        for msg in rx.try_iter() {
            match msg {
                TaskResult::SeriesViewerFrame { sop_uid, .. } => sent.frames.push(sop_uid),
                TaskResult::Structures3DReady { .. } => {
                    sent.structures = true;
                    sent.order.push("structures");
                }
                TaskResult::SeriesViewerDone { .. } => {
                    sent.done = true;
                    sent.order.push("done");
                }
                TaskResult::SeriesViewerError { error, .. } => sent.error = Some(error),
                _ => {}
            }
        }
        sent.frames.sort();
        sent
    }

    fn archive_with_two_slices() -> Arc<FakeArchive> {
        FakeArchive::new(vec![
            (SS_SOP, rtstruct(&["CT1", "CT2"])),
            ("CT1", ct_slice("CT1", 1)),
            ("CT2", ct_slice("CT2", 2)),
            ("CT_OLD", ct_slice("CT_OLD", 9)),
        ])
    }

    #[test]
    fn matching_cached_references_deliver_every_image_once() {
        let archive = archive_with_two_slices();
        let sent = run_load(&archive, Some(cached_info(&["CT1", "CT2"])));

        assert_eq!(sent.error, None);
        assert_eq!(sent.frames, ["CT1", "CT2"]);
        assert!(sent.structures && sent.done, "{sent:?}");
        let fetched = archive.fetched();
        for sop in [SS_SOP, "CT1", "CT2"] {
            let n = fetched.iter().filter(|s| *s == sop).count();
            assert_eq!(n, 1, "{sop} retrieved {n} times");
        }
    }

    /// The cached list is trusted as is (a SOP Instance UID names one
    /// unchanging object): the tab gets exactly those images, and nothing is
    /// compared against what the parsed structure set lists.
    #[test]
    fn cached_references_are_used_as_they_are() {
        let archive = archive_with_two_slices();
        let sent = run_load(&archive, Some(cached_info(&["CT_OLD", "CT1"])));

        assert_eq!(sent.error, None);
        assert_eq!(sent.frames, ["CT1", "CT_OLD"]);
        assert!(sent.structures && sent.done, "{sent:?}");
        assert!(
            !archive.fetched().iter().any(|s| s == "CT2"),
            "only the cached references are retrieved"
        );
    }

    /// The point of the cached path: the volume can be built from the images
    /// before the structure set is parsed; its structures follow.
    #[test]
    fn the_volume_is_released_before_the_structures() {
        let archive = archive_with_two_slices();
        let sent = run_load(&archive, Some(cached_info(&["CT1", "CT2"])));

        assert_eq!(sent.order, ["done", "structures"]);
    }

    #[test]
    fn without_a_cache_images_load_after_the_structure_set() {
        let archive = archive_with_two_slices();
        let sent = run_load(&archive, None);

        assert_eq!(sent.frames, ["CT1", "CT2"]);
        assert!(sent.structures && sent.done, "{sent:?}");
        assert_eq!(archive.fetched()[0], SS_SOP);
    }

    /// The images have already been released when the structure set turns out
    /// to be missing: they stay, the error is reported, and no structures come.
    #[test]
    fn a_missing_structure_set_is_reported_after_the_images() {
        let archive = FakeArchive::new(vec![("CT1", ct_slice("CT1", 1))]);
        let sent = run_load(&archive, Some(cached_info(&["CT1"])));

        assert!(sent.error.is_some(), "{sent:?}");
        assert_eq!(sent.frames, ["CT1"]);
        assert!(sent.done && !sent.structures, "{sent:?}");
    }

    fn img_ref(sop_class_uid: &str, series: &str) -> ReferencedImage {
        ReferencedImage {
            sop_instance_uid: "1.2.3.image".to_owned(),
            sop_class_uid: sop_class_uid.to_owned(),
            study_instance_uid: String::new(),
            series_instance_uid: series.to_owned(),
        }
    }

    #[test]
    fn failure_message_names_sop_class_and_referencing_object() {
        let msg = reference_failure_message(
            "retrieve",
            &img_ref("1.2.840.10008.5.1.4.1.1.2", "1.2.3.series"),
            "1.2.3.study",
            &ReferenceOrigin::new("RTSTRUCT", "Plan A", "1.2.3.ss"),
            "Could not read preamble bytes",
        );

        assert!(msg.contains("Could not retrieve referenced image 1.2.3.image"));
        assert!(msg.contains("SOP Class: 1.2.840.10008.5.1.4.1.1.2 (CT)"));
        assert!(msg.contains("Referenced from: RTSTRUCT \"Plan A\" [1.2.3.ss]"));
        assert!(msg.contains("Study: 1.2.3.study"));
        assert!(msg.contains("Series: 1.2.3.series"));
        assert!(msg.ends_with("Could not read preamble bytes"));
    }

    #[test]
    fn failure_message_degrades_on_missing_context() {
        let msg = reference_failure_message(
            "resolve",
            &img_ref("", ""),
            "",
            &ReferenceOrigin::new("KO", "", ""),
            "Missing referenced SeriesInstanceUID",
        );

        assert!(msg.contains("SOP Class: (not stated in the reference)"));
        assert!(msg.contains("Referenced from: KO\n"));
        assert!(msg.contains("Study: (unknown)"));
        assert!(msg.contains("Series: (unknown)"));
    }

    /// Axial slice positions at `zs`, keyed by a synthetic SOP UID.
    fn positions(zs: &[f32]) -> HashMap<String, [f32; 3]> {
        zs.iter()
            .enumerate()
            .map(|(i, z)| (format!("1.2.3.{i}"), [0.0, 0.0, *z]))
            .collect()
    }

    #[test]
    fn uniform_stack_reports_no_gap() {
        let axial = Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        assert!(describe_slice_gaps(&positions(&[0.0, 3.0, 6.0, 9.0]), axial).is_none());
        // A slice missing at the *end* of the stack is still uniform.
        assert!(describe_slice_gaps(&positions(&[0.0, 3.0, 6.0]), axial).is_none());
        // Too short to judge.
        assert!(describe_slice_gaps(&positions(&[0.0, 9.0]), axial).is_none());
    }

    #[test]
    fn missing_interior_slice_is_reported_as_a_gap() {
        let gaps = describe_slice_gaps(
            &positions(&[0.0, 3.0, 9.0, 12.0, 15.0]),
            Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        )
        .expect("gap detected");
        assert!(gaps.contains("1 gap(s)"), "{gaps}");
        assert!(gaps.contains("6.0 mm"), "{gaps}");
        assert!(gaps.contains("3.0 mm slice spacing"), "{gaps}");
    }

    #[test]
    fn warning_lists_first_failures_and_counts_the_rest() {
        let failures: Vec<String> = (0..5).map(|i| format!("failure {i}")).collect();
        let msg = skipped_images_warning(&failures, 120, &positions(&[0.0, 3.0, 6.0]), None);

        assert!(msg.starts_with("5 of 120 referenced images could not be loaded"));
        assert!(msg.contains("failure 0"));
        assert!(msg.contains("failure 2"));
        assert!(!msg.contains("failure 3"));
        assert!(msg.contains("… and 2 more, see the log."));
    }

    // ── Contour Geometric Type (3006,0042) ──────────────────────────────────

    /// The type is carried per contour into `ContourSamplingMetadata`; a
    /// missing tag and an unknown value both count as CLOSED_PLANAR.
    #[test]
    fn contour_geometric_type_is_parsed_per_contour() {
        let contour = |geometric_type: Option<&str>| {
            let image = InMemDicomObject::from_element_iter([
                elem(tags::REFERENCED_SOP_CLASS_UID, VR::UI, CT_CLASS),
                elem(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, "1.2.3.ct.1"),
            ]);
            let mut item = InMemDicomObject::from_element_iter([
                sq(tags::CONTOUR_IMAGE_SEQUENCE, vec![image]),
                DataElement::new(
                    tags::CONTOUR_DATA,
                    VR::DS,
                    PrimitiveValue::Strs(
                        ["0", "0", "0", "10", "0", "0", "10", "10", "0"]
                            .iter()
                            .map(|v| v.to_string())
                            .collect(),
                    ),
                ),
            ]);
            if let Some(t) = geometric_type {
                item.put(elem(tags::CONTOUR_GEOMETRIC_TYPE, VR::CS, t));
            }
            item
        };
        let roi = InMemDicomObject::from_element_iter([
            elem(tags::REFERENCED_ROI_NUMBER, VR::IS, "1"),
            sq(
                tags::CONTOUR_SEQUENCE,
                vec![
                    contour(Some("CLOSEDPLANAR_XOR")),
                    contour(Some("OPEN_PLANAR")),
                    contour(None),
                    contour(Some("NONSENSE")),
                ],
            ),
        ]);
        let obj = InMemDicomObject::from_element_iter([
            elem(tags::SOP_INSTANCE_UID, VR::UI, SS_SOP),
            sq(tags::ROI_CONTOUR_SEQUENCE, vec![roi]),
        ]);
        let structures =
            structures_from_rtstruct_standalone(&with_meta(obj, RTSTRUCT_CLASS, SS_SOP));
        assert_eq!(structures.len(), 1);
        let StructureGeometry::Contours(cg) = &structures[0].geometry else {
            panic!("RTSTRUCT gives contour geometry");
        };
        let types: Vec<ContourGeometricType> = cg
            .contour_sampling
            .iter()
            .map(|m| m.geometric_type)
            .collect();
        assert_eq!(
            types,
            vec![
                ContourGeometricType::ClosedPlanarXor,
                ContourGeometricType::OpenPlanar,
                ContourGeometricType::ClosedPlanar,
                ContourGeometricType::ClosedPlanar,
            ]
        );
    }

    // ── Bundle tree detail (plan-72) ─────────────────────────────────────────

    #[test]
    fn struct_detail_joins_names_types_and_colours_by_roi_number() {
        let roi = |n: &str, name: &str, alg: &str| {
            InMemDicomObject::from_element_iter(vec![
                elem(tags::ROI_NUMBER, VR::IS, n),
                elem(tags::ROI_NAME, VR::LO, name),
                elem(tags::ROI_GENERATION_ALGORITHM, VR::CS, alg),
            ])
        };
        // One value per component, as a file parsed off disk carries an IS
        // with VM 3.
        let contour = |n: &str, rgb: [&str; 3]| {
            let values = rgb.iter().map(|v| (*v).to_owned()).collect();
            InMemDicomObject::from_element_iter(vec![
                DataElement::new(
                    tags::ROI_DISPLAY_COLOR,
                    VR::IS,
                    PrimitiveValue::Strs(dicom_core::value::C::from_vec(values)),
                ),
                elem(tags::REFERENCED_ROI_NUMBER, VR::IS, n),
            ])
        };
        let obs = |n: &str, ty: &str| {
            InMemDicomObject::from_element_iter(vec![
                elem(tags::REFERENCED_ROI_NUMBER, VR::IS, n),
                elem(tags::RTROI_INTERPRETED_TYPE, VR::CS, ty),
            ])
        };
        let obj = InMemDicomObject::from_element_iter(vec![
            sq(
                tags::STRUCTURE_SET_ROI_SEQUENCE,
                vec![
                    roi("3", "PTV_70", "MANUAL"),
                    roi("9", "Rectum", ""),
                    roi("4", "Marker", ""),
                ],
            ),
            sq(
                tags::ROI_CONTOUR_SEQUENCE,
                vec![
                    contour("9", ["255", "0", "0"]),
                    contour("3", ["0", "128", "255"]),
                ],
            ),
            sq(
                tags::RTROI_OBSERVATIONS_SEQUENCE,
                vec![obs("3", "PTV"), obs("9", "ORGAN")],
            ),
        ]);
        let d = struct_detail(&obj);
        let got: Vec<(i32, &str, &str, Option<[u8; 3]>)> = d
            .rois
            .iter()
            .map(|r| {
                (
                    r.number,
                    r.name.as_str(),
                    r.interpreted_type.as_str(),
                    r.color,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (3, "PTV_70", "PTV", Some([0, 128, 255])),
                (9, "Rectum", "ORGAN", Some([255, 0, 0])),
                (4, "Marker", "", None),
            ]
        );
        assert_eq!(d.rois[0].generation_algorithm, "MANUAL");

        // Read only up to the observations' end, as the sweep does, the types
        // are still there; header-only, they are not.
        let header_only = InMemDicomObject::from_element_iter(
            obj.iter()
                .filter(|e| e.header().tag < tags::ROI_CONTOUR_SEQUENCE)
                .cloned(),
        );
        assert!(
            struct_detail(&header_only).rois[0]
                .interpreted_type
                .is_empty()
        );
    }
}
