// ---------------------------------------------------------------------------
// DICOM Segmentation (SEG) → MPR viewer.
//
// Parallel to `rtstruct_worker`: given a SEG series, resolve the underlying
// image set (via the Derivation Image / Referenced Series links), open it as
// the MPR background volume, decode each segment's binary voxel mask, and hand
// the segments to the viewer as source-agnostic `Structure3D { VoxelMask }`
// objects that reconstruct into the same smoothed 3D meshes as RTSTRUCT ROIs.
//
// Each frame's pixels are resampled through its ImageOrientationPatient onto a
// patient-axis-aligned grid, so every axis-aligned orientation (HFS/FFS/HFP/
// FFP/decubitus) is placed exactly; truly oblique frames are reconstructed
// approximately (see the `is_axial` guard).
// ---------------------------------------------------------------------------

use crate::app::types::TabId;
use log::{debug, warn};
use std::sync::{Arc, mpsc};

use dicom_object::DefaultDicomObject;

use crate::backend::DicomBackend;
use crate::model::{
    ImageVolume, RawFrame, SegMask, Structure3D, StructureGeometry, StructureSource,
};

use super::series_worker::decode_instance;
use super::types::TaskResult;
use crate::dicomhelper::read::prim_str;
use crate::dicomhelper::rt::seg::{
    ParsedSegment, SourceRef, dot, parse_seg_instance, slice_normal,
};
use dicom_dictionary_std::tags;

// ── DICOM tags ────────────────────────────────────────────────────────────────

// ── Public entry point ─────────────────────────────────────────────────────────

pub(super) fn load_seg_into_mpr(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    // ── 1. Retrieve every SEG instance in the series ───────────────────────
    let mut seg_objects: Vec<DefaultDicomObject> = Vec::new();
    let res = backend.get_series_objects(&study_uid, &series_uid, &mut |obj| {
        seg_objects.push(obj);
    });
    if let Err(e) = res {
        fail(
            &tx,
            &ctx,
            tab_id,
            format!("Could not retrieve SEG series: {e}"),
        );
        return;
    }
    if seg_objects.is_empty() {
        fail(
            &tx,
            &ctx,
            tab_id,
            "SEG series contains no instances.".to_owned(),
        );
        return;
    }

    // ── 2. Parse every SEG instance into per-segment voxel masks ───────────
    let mut parsed_segments: Vec<ParsedSegment> = Vec::new();
    let mut source_series: Vec<SourceRef> = Vec::new();
    let mut series_description = String::new();
    for obj in &seg_objects {
        if series_description.is_empty() {
            series_description = prim_str(obj, tags::SERIES_DESCRIPTION);
        }
        match parse_seg_instance(obj) {
            Ok(parsed) => {
                for s in parsed.source_series_uids {
                    if !source_series.contains(&s) {
                        source_series.push(s);
                    }
                }
                parsed_segments.extend(parsed.segments);
            }
            Err(e) => warn!("SEG: skipping instance: {e}"),
        }
    }
    // Keep the global preference order (image series, most instances first).
    source_series.sort_by(|a, b| b.image_like.cmp(&a.image_like).then(b.count.cmp(&a.count)));

    if parsed_segments.is_empty() {
        fail(
            &tx,
            &ctx,
            tab_id,
            "SEG series produced no reconstructable segments.".to_owned(),
        );
        return;
    }

    // ── 3. Resolve & build the background image volume ─────────────────────
    // The SEG carries self-contained geometry, so if the source images cannot
    // be resolved we still open the viewer over a synthesized empty volume that
    // spans the segmentation extent.
    let (volume_origin, volume, window) =
        match load_source_volume(&backend, &study_uid, &source_series) {
            Some((origin, volume, window)) => (origin, volume, window),
            None => {
                warn!(
                    "SEG: source images unresolved — rendering segments without a background volume"
                );
                let synth = synthesize_empty_volume(&parsed_segments);
                (synth.origin, synth, None)
            }
        };

    let (wc, ww) = window.unwrap_or((40.0, 400.0));
    let _ = tx.send(TaskResult::SeriesViewerWl { tab_id, wc, ww });
    let _ = tx.send(TaskResult::MprVolumeReady { tab_id, volume });

    // ── 4. Materialize source-agnostic structures ──────────────────────────
    let source = StructureSource {
        modality: "SEG".to_owned(),
        label: series_description.clone(),
        key: series_uid.clone(),
    };
    let structures = materialize_segments(parsed_segments, volume_origin, &source);

    let label = if series_description.is_empty() {
        "SEG".to_owned()
    } else {
        series_description
    };
    let _ = tx.send(TaskResult::Structures3DReady {
        tab_id,
        structures,
        label,
    });
    // NB: do not send `SeriesViewerDone` — that drives the streaming-frame
    // finalization path, which would rebuild the volume from the (empty) frame
    // inbox and leave the tab spinner stuck. `MprVolumeReady` already cleared
    // the loading flag.
    ctx.request_repaint();
}

fn fail(tx: &mpsc::Sender<TaskResult>, ctx: &egui::Context, tab_id: TabId, error: String) {
    let _ = tx.send(TaskResult::SeriesViewerError { tab_id, error });
    ctx.request_repaint();
}

// ── Parsed intermediate types ───────────────────────────────────────────────────

// ── SEG instance parsing ─────────────────────────────────────────────────────────

// ── Pixel data ───────────────────────────────────────────────────────────────

// ── Patient-axis-aligned voxel placement ─────────────────────────────────────

// ── Source volume resolution ─────────────────────────────────────────────────────

/// Try each candidate source series (each with its own study UID, since SEG
/// source images often live in a different study); return the first that yields
/// a decodable gray volume, plus that volume's origin (patient mm) and the
/// source images' window (center, width) if present.
type SourceVolume = ([f32; 3], ImageVolume, Option<(f64, f64)>);
pub(super) fn load_source_volume(
    backend: &Arc<dyn DicomBackend>,
    seg_study_uid: &str,
    source_series: &[SourceRef],
) -> Option<SourceVolume> {
    source_series.iter().find_map(|candidate| {
        let study_uid = if candidate.study_uid.is_empty() {
            seg_study_uid
        } else {
            candidate.study_uid.as_str()
        };
        let volume = load_series_volume(backend, study_uid, &candidate.series_uid);
        if volume.is_none() {
            debug!(
                "SEG: source series {} (study {}) unresolved or empty",
                candidate.series_uid, study_uid
            );
        }
        volume
    })
}

/// Read one image series into a volume the way a viewer would: decode every
/// instance, sort by position along the slice normal, build. Returns the
/// volume's origin (patient mm) and the series' window, if it has one.
pub(super) fn load_series_volume(
    backend: &Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
) -> Option<SourceVolume> {
    let mut frames: Vec<RawFrame> = Vec::new();
    let mut spacing_mm = None;
    let mut iop = None;
    let mut modality = None;
    let mut window = None;
    let mut mr = None;

    let res = backend.get_series_objects(study_uid, series_uid, &mut |obj| {
        if let Ok(decoded) = decode_instance(obj) {
            spacing_mm = spacing_mm.or(decoded.spacing_mm);
            iop = iop.or(decoded.iop);
            modality = modality.clone().or(decoded.modality.clone());
            window = window.or(decoded.window);
            mr = mr.or(decoded.mr);
            frames.extend(decoded.frames);
        }
    });
    if res.is_err() || frames.is_empty() {
        return None;
    }

    let normal = iop.map(slice_normal).unwrap_or([0.0, 0.0, 1.0]);
    frames.sort_by(|a, b| {
        let ta = gray_ipp(a).map(|p| dot(p, normal));
        let tb = gray_ipp(b).map(|p| dot(p, normal));
        ta.partial_cmp(&tb).unwrap_or(std::cmp::Ordering::Equal)
    });
    let origin = gray_ipp(frames.first()?).unwrap_or([0.0, 0.0, 0.0]);

    let mut volume = ImageVolume::build(&frames, spacing_mm, Some(origin), iop, modality, |_| {})?;
    volume.mr = mr;
    if crate::config::AppSettings::load_or_default().fill_single_slice_gaps {
        volume.fill_single_slice_gaps();
    }
    Some((origin, volume, window))
}

/// Build an empty (all-zero) volume that spans the union of all segment
/// bounding boxes in patient mm, used when the source image set cannot be
/// resolved. Provides the MPR coordinate frame and slice extent so the user can
/// still scroll to the segments.
pub(super) fn synthesize_empty_volume(segments: &[ParsedSegment]) -> ImageVolume {
    use ndarray::Array3;
    const MAX_SYNTH_VOXELS: usize = 8_000_000;

    // Union bounding box (patient mm) across all cropped segment grids.
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    // Finest spacing per axis so no segment is under-sampled.
    let mut spacing = [f32::INFINITY; 3]; // [dx, dy, dz]
    for s in segments {
        let (nz, ny, nx) = s.dims;
        let (dz, dy, dx) = s.spacing;
        let o = s.origin_patient_mm;
        let ext = [
            (nx.saturating_sub(1)) as f32 * dx,
            (ny.saturating_sub(1)) as f32 * dy,
            (nz.saturating_sub(1)) as f32 * dz,
        ];
        for i in 0..3 {
            lo[i] = lo[i].min(o[i]);
            hi[i] = hi[i].max(o[i] + ext[i]);
        }
        spacing[0] = spacing[0].min(dx);
        spacing[1] = spacing[1].min(dy);
        spacing[2] = spacing[2].min(dz);
    }
    for v in &mut spacing {
        if !v.is_finite() || *v <= 0.0 {
            *v = 1.0;
        }
    }

    // Grow the grid until it fits within the synth voxel budget, coarsening the
    // spacing if a large multi-segment union would otherwise be too big.
    let dims_for = |sp: [f32; 3]| -> [usize; 3] {
        [
            ((hi[0] - lo[0]) / sp[0]).ceil().max(1.0) as usize + 1,
            ((hi[1] - lo[1]) / sp[1]).ceil().max(1.0) as usize + 1,
            ((hi[2] - lo[2]) / sp[2]).ceil().max(1.0) as usize + 1,
        ]
    };
    let mut sp = spacing;
    let mut dims = dims_for(sp);
    while dims[0] * dims[1] * dims[2] > MAX_SYNTH_VOXELS {
        sp = [sp[0] * 2.0, sp[1] * 2.0, sp[2] * 2.0];
        dims = dims_for(sp);
    }

    // ImageVolume layout is [nz, ny, nx]; spacing is (dz, dy, dx).
    let data = Array3::<f32>::zeros([dims[2], dims[1], dims[0]]);
    ImageVolume::uniform(
        data,
        (sp[2], sp[1], sp[0]),
        lo,
        Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        Some("SEG".to_owned()),
    )
}

// ── Materialization to MPR-local structures ──────────────────────────────────────

pub(super) fn materialize_segments(
    parsed: Vec<ParsedSegment>,
    volume_origin: [f32; 3],
    source: &StructureSource,
) -> Vec<Structure3D> {
    materialize_segments_placed(parsed, volume_origin, source, None)
}

/// [`materialize_segments`] for segments in another frame of reference than
/// the volume's: each mask is first moved by `to_canvas` (its frame → the
/// volume's, patient mm), then shifted to MPR-local mm — the shift still
/// happens exactly once. A segment whose moved mask would be too large is
/// dropped with a warning.
pub(super) fn materialize_segments_placed(
    parsed: Vec<ParsedSegment>,
    volume_origin: [f32; 3],
    source: &StructureSource,
    to_canvas: Option<&crate::model::matrix4::Mat4>,
) -> Vec<Structure3D> {
    parsed
        .into_iter()
        .filter_map(|seg| {
            let patient = SegMask {
                origin_mm: seg.origin_patient_mm,
                spacing: seg.spacing,
                dims: seg.dims,
                occupancy: seg.occupancy,
            };
            let mut mask = match to_canvas {
                None => patient,
                Some(m) => match crate::model::seg_mask::transform_rigid(&patient, m) {
                    Some(moved) => moved,
                    None => {
                        warn!(
                            "SEG: segment '{}' could not be registered — skipping",
                            seg.label
                        );
                        return None;
                    }
                },
            };
            for (o, v) in mask.origin_mm.iter_mut().zip(volume_origin) {
                *o -= v;
            }
            Some(Structure3D {
                name: seg.label,
                interpreted_type: String::new(),
                roi_number: None,
                color: seg.color,
                visible: true,
                geometry: StructureGeometry::VoxelMask(mask),
                source: source.clone(),
            })
        })
        .collect()
}

// ── Functional-group / value helpers ─────────────────────────────────────────────

// ── Generic DICOM read helpers ────────────────────────────────────────────────────

fn gray_ipp(frame: &RawFrame) -> Option<[f32; 3]> {
    match frame {
        RawFrame::Gray {
            image_position: Some(p),
            ..
        } => Some(*p),
        _ => None,
    }
}
