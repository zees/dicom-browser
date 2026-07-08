// ---------------------------------------------------------------------------
// DICOM Segmentation (SEG) → MPR viewer.
//
// Parallel to `rtstruct_worker`: given a SEG series, resolve the underlying
// image set (via the Derivation Image / Referenced Series links), open it as
// the MPR background volume, decode each segment's binary voxel mask, and hand
// the segments to the viewer as source-agnostic `Structure3D { VoxelMask }`
// objects that reconstruct into the same smoothed 3D meshes as RTSTRUCT ROIs.
//
// Only axial (approximately identity ImageOrientationPatient) frames are
// reconstructed accurately — the dominant case for clinical SEG objects and
// consistent with the RTSTRUCT contour pipeline's axial assumption.
// ---------------------------------------------------------------------------

use log::{debug, warn};
use std::sync::{Arc, mpsc};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};
use egui::Color32;

use crate::backend::DicomBackend;
use crate::model::{ImageVolume, RawFrame, SegMask, Structure3D, StructureGeometry};

use super::series_worker::decode_instance;
use super::types::TaskResult;

// ── DICOM tags ────────────────────────────────────────────────────────────────
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

const TAG_SEGMENTATION_TYPE: Tag = Tag(0x0062, 0x0001);
const TAG_SEGMENT_SEQ: Tag = Tag(0x0062, 0x0002);
const TAG_SEGMENT_NUMBER: Tag = Tag(0x0062, 0x0004);
const TAG_SEGMENT_LABEL: Tag = Tag(0x0062, 0x0005);
const TAG_RECOMMENDED_DISPLAY_CIELAB: Tag = Tag(0x0062, 0x000D);
const TAG_MAX_FRACTIONAL_VALUE: Tag = Tag(0x0062, 0x000E);
const TAG_SEGMENT_IDENTIFICATION_SEQ: Tag = Tag(0x0062, 0x000A);
const TAG_REFERENCED_SEGMENT_NUMBER: Tag = Tag(0x0062, 0x000B);

const TAG_SHARED_FG_SEQ: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG_SEQ: Tag = Tag(0x5200, 0x9230);
const TAG_PLANE_POSITION_SEQ: Tag = Tag(0x0020, 0x9113);
const TAG_PLANE_ORIENTATION_SEQ: Tag = Tag(0x0020, 0x9116);
const TAG_PIXEL_MEASURES_SEQ: Tag = Tag(0x0028, 0x9110);
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_SPACING_BETWEEN_SLICES: Tag = Tag(0x0018, 0x0088);
const TAG_SLICE_THICKNESS: Tag = Tag(0x0018, 0x0050);

const TAG_REFERENCED_SERIES_SEQ: Tag = Tag(0x0008, 0x1115);
const TAG_STUDIES_CONTAINING_SEQ: Tag = Tag(0x0008, 0x1200);
const TAG_REFERENCED_INSTANCE_SEQ: Tag = Tag(0x0008, 0x114A);
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_REFERENCED_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);

/// Guard against pathological grids (mirrors structure_mesh MAX_SDF_VOXELS).
const MAX_MASK_VOXELS: usize = 64_000_000;

// ── Public entry point ─────────────────────────────────────────────────────────

pub(super) fn load_seg_into_mpr(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    tab_idx: usize,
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
            tab_idx,
            format!("Could not retrieve SEG series: {e}"),
        );
        return;
    }
    if seg_objects.is_empty() {
        fail(
            &tx,
            &ctx,
            tab_idx,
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
            series_description = prim_str(obj, TAG_SERIES_DESCRIPTION);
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
            tab_idx,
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
    let _ = tx.send(TaskResult::SeriesViewerWl { tab_idx, wc, ww });
    let _ = tx.send(TaskResult::MprVolumeReady { tab_idx, volume });

    // ── 4. Materialize source-agnostic structures ──────────────────────────
    let structures = materialize_segments(parsed_segments, volume_origin);

    let label = if series_description.is_empty() {
        "SEG".to_owned()
    } else {
        series_description
    };
    let _ = tx.send(TaskResult::Structures3DReady {
        tab_idx,
        structures,
        label,
    });
    // NB: do not send `SeriesViewerDone` — that drives the streaming-frame
    // finalization path, which would rebuild the volume from the (empty) frame
    // inbox and leave the tab spinner stuck. `MprVolumeReady` already cleared
    // the loading flag.
    ctx.request_repaint();
}

fn fail(tx: &mpsc::Sender<TaskResult>, ctx: &egui::Context, tab_idx: usize, error: String) {
    let _ = tx.send(TaskResult::SeriesViewerError { tab_idx, error });
    ctx.request_repaint();
}

// ── Parsed intermediate types ───────────────────────────────────────────────────

/// One segment decoded off a single SEG instance, in patient-space geometry
/// (not yet shifted to the MPR-local origin).
#[derive(Clone)]
pub(super) struct ParsedSegment {
    label: String,
    color: Color32,
    /// Grid origin (centre of voxel (0,0,0)) in patient mm.
    origin_patient_mm: [f32; 3],
    /// (dz, dy, dx) in mm.
    spacing: (f32, f32, f32),
    /// (nz, ny, nx).
    dims: (usize, usize, usize),
    occupancy: Vec<bool>,
}

/// A candidate source image set the SEG derives from.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct SourceRef {
    study_uid: String,
    pub(super) series_uid: String,
    /// True when the referenced instances are image storage (CT/MR/PT/…) rather
    /// than RT objects — the series we actually want as the background volume.
    image_like: bool,
    /// Number of referenced instances (slice count) — used to prefer the real
    /// image volume over incidental single-instance references.
    count: usize,
}

pub(super) struct ParsedSegInstance {
    pub(super) segments: Vec<ParsedSegment>,
    pub(super) source_series_uids: Vec<SourceRef>,
}

// ── SEG instance parsing ─────────────────────────────────────────────────────────

pub(super) fn parse_seg_instance(obj: &DefaultDicomObject) -> Result<ParsedSegInstance, String> {
    let rows = int_at(obj, TAG_ROWS).ok_or("missing Rows")? as usize;
    let cols = int_at(obj, TAG_COLS).ok_or("missing Columns")? as usize;
    let nframes = int_at(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1) as usize;
    let bits = int_at(obj, TAG_BITS_ALLOCATED).unwrap_or(1) as usize;

    if rows == 0 || cols == 0 || nframes == 0 {
        return Err("degenerate frame dimensions".to_owned());
    }

    let seg_type = prim_str(obj, TAG_SEGMENTATION_TYPE).to_uppercase();
    let fractional = seg_type.contains("FRACTIONAL");
    let max_fractional = int_at(obj, TAG_MAX_FRACTIONAL_VALUE).unwrap_or(255).max(1) as u32;
    let expected_bits = if fractional { 8 } else { 1 };
    if bits != expected_bits {
        debug!(
            "SEG: BitsAllocated={bits}, expected {expected_bits} for {seg_type} — decoding may be wrong"
        );
    }

    // Segment metadata keyed by Segment Number.
    let segment_meta = parse_segment_metadata(obj);

    // Shared functional-group fallbacks (orientation / pixel measures).
    let shared = seq_item0(obj, TAG_SHARED_FG_SEQ);
    let shared_iop = shared.as_ref().and_then(plane_orientation);
    let shared_measures = shared.as_ref().and_then(pixel_measures);

    // Per-frame functional groups: one item per frame.
    let per_frame = sequence_items(obj, TAG_PER_FRAME_FG_SEQ);
    if per_frame.len() != nframes {
        debug!(
            "SEG: per-frame functional group count {} != NumberOfFrames {}",
            per_frame.len(),
            nframes
        );
    }

    // Pixel data (bit-packed binary, or 1 byte/pixel fractional).
    let px = obj
        .element_opt(TAG_PIXEL_DATA)
        .ok()
        .flatten()
        .ok_or("missing PixelData")?
        .to_bytes()
        .map_err(|e| format!("read PixelData: {e}"))?
        .to_vec();

    let frame_len = rows * cols;

    // Collect per-frame geometry + segment assignment.
    struct FrameInfo {
        ipp: [f32; 3],
        seg_num: i32,
    }
    let mut frame_infos: Vec<Option<FrameInfo>> = Vec::with_capacity(nframes);
    let mut iop = shared_iop;
    let mut measures = shared_measures;
    for f in 0..nframes {
        let item = per_frame.get(f);
        let ipp = item.and_then(plane_position);
        let seg_num = item.and_then(referenced_segment_number).unwrap_or(1);
        if iop.is_none() {
            iop = item.and_then(plane_orientation);
        }
        if measures.is_none() {
            measures = item.and_then(pixel_measures);
        }
        frame_infos.push(ipp.map(|ipp| FrameInfo { ipp, seg_num }));
    }

    let iop = iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let (row_sp, col_sp, slice_sp_hint) = measures.unwrap_or((1.0, 1.0, None));
    if !is_axial(iop) {
        debug!("SEG: non-axial ImageOrientationPatient {iop:?} — reconstruction is approximate");
    }

    // Reconstruct along the patient z axis (axial assumption). Group frames by
    // distinct z (ImagePositionPatient[2]) to size the slice stack.
    let mut zs: Vec<f32> = frame_infos.iter().flatten().map(|fi| fi.ipp[2]).collect();
    if zs.is_empty() {
        return Err("no frame plane positions".to_owned());
    }
    zs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    zs.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
    let dz = slice_sp_hint
        .filter(|v| *v > 0.0)
        .or_else(|| (zs.len() >= 2).then(|| (zs[1] - zs[0]).abs()))
        .filter(|v| *v > 0.0)
        .unwrap_or(1.0);
    let z0 = zs[0];

    // In-plane origin: the shared x/y of the axial frames (take the min-z frame).
    let anchor = frame_infos
        .iter()
        .flatten()
        .min_by(|a, b| {
            a.ipp[2]
                .partial_cmp(&b.ipp[2])
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .ok_or("no anchor frame")?;

    // Frame plane → integer z index (0-based over the sorted distinct planes).
    let plane_index = |z: f32| -> i32 { ((z - z0) / dz).round() as i32 };

    // Collect occupied voxels per segment in integer (z, row, col) coordinates.
    // SEG frames are typically stored at the full source-image resolution
    // (e.g. 1024²) while a segment occupies a tiny region, so we crop each
    // segment to its own bounding box rather than meshing the whole frame — the
    // full grid would blow past the SDF voxel budget for a handful of voxels.
    use std::collections::BTreeMap;
    let mut seg_voxels: BTreeMap<i32, Vec<(i32, i32, i32)>> = BTreeMap::new();

    for (f, info) in frame_infos.iter().enumerate() {
        let Some(info) = info else { continue };
        let z = plane_index(info.ipp[2]);
        let voxels = seg_voxels.entry(info.seg_num).or_default();
        for p in 0..frame_len {
            let occ = if fractional {
                let byte_off = f * frame_len + p;
                px.get(byte_off)
                    .map(|&v| (v as u32) * 2 >= max_fractional)
                    .unwrap_or(false)
            } else {
                let bit = f * frame_len + p;
                px.get(bit >> 3)
                    .map(|&byte| (byte >> (bit & 7)) & 1 == 1)
                    .unwrap_or(false)
            };
            if occ {
                voxels.push((z, (p / cols) as i32, (p % cols) as i32));
            }
        }
    }

    // One-voxel empty border so the iso-surface closes and the distance
    // transform always has an "outside" reference voxel.
    const MARGIN: i32 = 1;
    let mut segments = Vec::new();
    for (seg_num, voxels) in seg_voxels {
        if voxels.is_empty() {
            continue;
        }
        let mut lo = [i32::MAX; 3];
        let mut hi = [i32::MIN; 3];
        for &(z, r, c) in &voxels {
            for (i, v) in [z, r, c].into_iter().enumerate() {
                lo[i] = lo[i].min(v);
                hi[i] = hi[i].max(v);
            }
        }
        let z_lo = lo[0] - MARGIN;
        let r_lo = lo[1] - MARGIN;
        let c_lo = lo[2] - MARGIN;
        let nz_c = (hi[0] - z_lo + 1 + MARGIN) as usize;
        let ny_c = (hi[1] - r_lo + 1 + MARGIN) as usize;
        let nx_c = (hi[2] - c_lo + 1 + MARGIN) as usize;
        let total = nx_ny_nz(nx_c, ny_c, nz_c);
        if total == 0 || total > MAX_MASK_VOXELS {
            warn!("SEG: segment {seg_num} grid too large ({total} voxels) — skipping");
            continue;
        }

        let mut occupancy = vec![false; total];
        for &(z, r, c) in &voxels {
            let zi = (z - z_lo) as usize;
            let yi = (r - r_lo) as usize;
            let xi = (c - c_lo) as usize;
            occupancy[zi * ny_c * nx_c + yi * nx_c + xi] = true;
        }

        // Patient-mm centre of the cropped voxel (0,0,0). For axial frames the
        // in-plane axes map col→x, row→y from the anchor frame's IPP.
        let origin_patient_mm = [
            anchor.ipp[0] + c_lo as f32 * col_sp,
            anchor.ipp[1] + r_lo as f32 * row_sp,
            z0 + z_lo as f32 * dz,
        ];

        let (label, color) = segment_meta.get(&seg_num).cloned().unwrap_or_else(|| {
            (
                format!("Segment {seg_num}"),
                fallback_color(seg_num as usize),
            )
        });
        debug!(
            "SEG: segment {seg_num} '{label}' voxels={} dims=({nz_c},{ny_c},{nx_c}) spacing=({dz},{row_sp},{col_sp})",
            voxels.len()
        );
        segments.push(ParsedSegment {
            label,
            color,
            origin_patient_mm,
            spacing: (dz, row_sp, col_sp),
            dims: (nz_c, ny_c, nx_c),
            occupancy,
        });
    }

    let seg_study_uid = prim_str(obj, TAG_STUDY_INSTANCE_UID);
    let source_series_uids = parse_source_series(obj, &seg_study_uid);

    Ok(ParsedSegInstance {
        segments,
        source_series_uids,
    })
}

/// Parse Segment Sequence → (segment number → (label, color)).
fn parse_segment_metadata(
    obj: &DefaultDicomObject,
) -> std::collections::HashMap<i32, (String, Color32)> {
    let mut map = std::collections::HashMap::new();
    for (idx, item) in sequence_items(obj, TAG_SEGMENT_SEQ).iter().enumerate() {
        let seg_num = int_at(item, TAG_SEGMENT_NUMBER).unwrap_or(idx as i64 + 1) as i32;
        let label = {
            let l = prim_str(item, TAG_SEGMENT_LABEL);
            if l.is_empty() {
                format!("Segment {seg_num}")
            } else {
                l
            }
        };
        let color = cielab_element(item)
            .map(|(l, a, b)| cielab_to_rgb(l, a, b))
            .unwrap_or_else(|| fallback_color(seg_num as usize));
        map.insert(seg_num, (label, color));
    }
    map
}

/// Collect candidate source image sets. The SEG's source images are commonly in
/// a *different* study than the SEG itself, referenced through the Studies
/// Containing Other Referenced Instances Sequence (0008,1200) — each item of
/// which carries its own Study Instance UID and a nested Referenced Series
/// Sequence. A top-level Referenced Series Sequence (same study) is also honored.
fn parse_source_series(obj: &DefaultDicomObject, seg_study_uid: &str) -> Vec<SourceRef> {
    let mut out: Vec<SourceRef> = Vec::new();

    let mut collect = |study_uid: &str, series_item: &InMemDicomObject| {
        let series_uid = prim_str(series_item, TAG_SERIES_INSTANCE_UID);
        if series_uid.is_empty() {
            return;
        }
        let ref_instances = sequence_items(series_item, TAG_REFERENCED_INSTANCE_SEQ);
        let count = ref_instances.len();
        let image_like = ref_instances
            .first()
            .map(|it| is_image_sop_class(&prim_str(it, TAG_REFERENCED_SOP_CLASS_UID)))
            .unwrap_or(true);
        let candidate = SourceRef {
            study_uid: study_uid.to_owned(),
            series_uid,
            image_like,
            count,
        };
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    };

    // Top-level Referenced Series Sequence → same study as the SEG.
    for series_item in sequence_items(obj, TAG_REFERENCED_SERIES_SEQ) {
        collect(seg_study_uid, &series_item);
    }
    // Studies Containing Other Referenced Instances Sequence → per-study.
    for study_item in sequence_items(obj, TAG_STUDIES_CONTAINING_SEQ) {
        let study_uid = prim_str(&study_item, TAG_STUDY_INSTANCE_UID);
        let study_uid = if study_uid.is_empty() {
            seg_study_uid.to_owned()
        } else {
            study_uid
        };
        for series_item in sequence_items(&study_item, TAG_REFERENCED_SERIES_SEQ) {
            collect(&study_uid, &series_item);
        }
    }

    // Prefer image series, then the one with the most referenced instances.
    out.sort_by(|a, b| {
        b.image_like
            .cmp(&a.image_like)
            .then(b.count.cmp(&a.count))
    });
    out
}

/// True for standard image storage SOP classes (CT/MR/PT/…), false for RT
/// objects (RTSTRUCT/RTPLAN/RTDOSE), SEG, SR, etc.
pub(super) fn is_image_sop_class(uid: &str) -> bool {
    const NON_IMAGE: [&str; 6] = [
        "1.2.840.10008.5.1.4.1.1.481.3", // RT Structure Set
        "1.2.840.10008.5.1.4.1.1.481.5", // RT Plan
        "1.2.840.10008.5.1.4.1.1.481.2", // RT Dose
        "1.2.840.10008.5.1.4.1.1.481.1", // RT Image
        "1.2.840.10008.5.1.4.1.1.66.4",  // Segmentation
        "1.2.840.10008.5.1.4.1.1.11.1",  // Grayscale Softcopy Presentation State
    ];
    uid.starts_with("1.2.840.10008.5.1.4.1.1.") && !NON_IMAGE.contains(&uid)
}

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
    for candidate in source_series {
        let study_uid = if candidate.study_uid.is_empty() {
            seg_study_uid
        } else {
            candidate.study_uid.as_str()
        };
        let mut frames: Vec<RawFrame> = Vec::new();
        let mut spacing_mm = None;
        let mut iop = None;
        let mut modality = None;
        let mut window = None;

        let res = backend.get_series_objects(study_uid, &candidate.series_uid, &mut |obj| {
            if let Ok(decoded) = decode_instance(obj) {
                spacing_mm = spacing_mm.or(decoded.spacing_mm);
                iop = iop.or(decoded.iop);
                modality = modality.clone().or(decoded.modality.clone());
                window = window.or(decoded.window);
                frames.extend(decoded.frames);
            }
        });
        if res.is_err() || frames.is_empty() {
            debug!(
                "SEG: source series {} (study {}) unresolved or empty",
                candidate.series_uid, study_uid
            );
            continue;
        }

        let normal = iop.map(slice_normal).unwrap_or([0.0, 0.0, 1.0]);
        frames.sort_by(|a, b| {
            let ta = gray_ipp(a).map(|p| dot(p, normal));
            let tb = gray_ipp(b).map(|p| dot(p, normal));
            ta.partial_cmp(&tb).unwrap_or(std::cmp::Ordering::Equal)
        });
        let origin = gray_ipp(frames.first()?).unwrap_or([0.0, 0.0, 0.0]);

        let volume = ImageVolume::build(&frames, spacing_mm, Some(origin), iop, modality, |_| {})?;
        return Some((origin, volume, window));
    }
    None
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
    ImageVolume {
        data,
        spacing: (sp[2], sp[1], sp[0]),
        origin: lo,
        iop: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        modality: Some("SEG".to_owned()),
    }
}

// ── Materialization to MPR-local structures ──────────────────────────────────────

pub(super) fn materialize_segments(
    parsed: Vec<ParsedSegment>,
    volume_origin: [f32; 3],
) -> Vec<Structure3D> {
    parsed
        .into_iter()
        .map(|seg| {
            let origin_mm = [
                seg.origin_patient_mm[0] - volume_origin[0],
                seg.origin_patient_mm[1] - volume_origin[1],
                seg.origin_patient_mm[2] - volume_origin[2],
            ];
            Structure3D {
                name: seg.label,
                interpreted_type: String::new(),
                color: seg.color,
                visible: true,
                geometry: StructureGeometry::VoxelMask(SegMask {
                    origin_mm,
                    spacing: seg.spacing,
                    dims: seg.dims,
                    occupancy: seg.occupancy,
                }),
            }
        })
        .collect()
}

// ── Functional-group / value helpers ─────────────────────────────────────────────

fn plane_position(item: &InMemDicomObject) -> Option<[f32; 3]> {
    let seq = seq_item0(item, TAG_PLANE_POSITION_SEQ)?;
    triple(&seq, TAG_IMAGE_POSITION)
}

fn plane_orientation(item: &InMemDicomObject) -> Option<[f32; 6]> {
    let seq = seq_item0(item, TAG_PLANE_ORIENTATION_SEQ)?;
    sextuple(&seq, TAG_IMAGE_ORIENTATION)
}

/// Returns (row_spacing, col_spacing, slice_spacing_hint).
fn pixel_measures(item: &InMemDicomObject) -> Option<(f32, f32, Option<f32>)> {
    let seq = seq_item0(item, TAG_PIXEL_MEASURES_SEQ)?;
    let (row_sp, col_sp) = pair(&seq, TAG_PIXEL_SPACING)?;
    let slice =
        float_at(&seq, TAG_SPACING_BETWEEN_SLICES).or_else(|| float_at(&seq, TAG_SLICE_THICKNESS));
    Some((row_sp, col_sp, slice))
}

fn referenced_segment_number(item: &InMemDicomObject) -> Option<i32> {
    let seq = seq_item0(item, TAG_SEGMENT_IDENTIFICATION_SEQ)?;
    int_at(&seq, TAG_REFERENCED_SEGMENT_NUMBER).map(|v| v as i32)
}

fn cielab_element(item: &InMemDicomObject) -> Option<(u16, u16, u16)> {
    let elem = item.element_opt(TAG_RECOMMENDED_DISPLAY_CIELAB).ok()??;
    let vals = elem.uint16_slice().ok()?;
    Some((*vals.first()?, *vals.get(1)?, *vals.get(2)?))
}

// ── Generic DICOM read helpers ────────────────────────────────────────────────────

fn sequence_items(obj: &InMemDicomObject, tag: Tag) -> Vec<InMemDicomObject> {
    match obj.element_opt(tag) {
        Ok(Some(elem)) => match elem.value() {
            DicomValue::Sequence(seq) => seq.items().to_vec(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn seq_item0(obj: &InMemDicomObject, tag: Tag) -> Option<InMemDicomObject> {
    match obj.element_opt(tag).ok()??.value() {
        DicomValue::Sequence(seq) => seq.items().first().cloned(),
        _ => None,
    }
}

fn prim_str(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn int_at(obj: &InMemDicomObject, tag: Tag) -> Option<i64> {
    obj.element_opt(tag).ok().flatten()?.to_int::<i64>().ok()
}

fn float_at(obj: &InMemDicomObject, tag: Tag) -> Option<f32> {
    obj.element_opt(tag).ok().flatten()?.to_float32().ok()
}

fn pair(obj: &InMemDicomObject, tag: Tag) -> Option<(f32, f32)> {
    let v = obj.element_opt(tag).ok()??.strings().ok()?;
    Some((
        v.first()?.trim().parse().ok()?,
        v.get(1)?.trim().parse().ok()?,
    ))
}

fn triple(obj: &InMemDicomObject, tag: Tag) -> Option<[f32; 3]> {
    let v = obj.element_opt(tag).ok()??.strings().ok()?;
    Some([
        v.first()?.trim().parse().ok()?,
        v.get(1)?.trim().parse().ok()?,
        v.get(2)?.trim().parse().ok()?,
    ])
}

fn sextuple(obj: &InMemDicomObject, tag: Tag) -> Option<[f32; 6]> {
    let v = obj.element_opt(tag).ok()??.strings().ok()?;
    Some([
        v.first()?.trim().parse().ok()?,
        v.get(1)?.trim().parse().ok()?,
        v.get(2)?.trim().parse().ok()?,
        v.get(3)?.trim().parse().ok()?,
        v.get(4)?.trim().parse().ok()?,
        v.get(5)?.trim().parse().ok()?,
    ])
}

fn gray_ipp(frame: &RawFrame) -> Option<[f32; 3]> {
    match frame {
        RawFrame::Gray {
            image_position: Some(p),
            ..
        } => Some(*p),
        _ => None,
    }
}

fn slice_normal(iop: [f32; 6]) -> [f32; 3] {
    let r = [iop[0], iop[1], iop[2]];
    let c = [iop[3], iop[4], iop[5]];
    let n = [
        r[1] * c[2] - r[2] * c[1],
        r[2] * c[0] - r[0] * c[2],
        r[0] * c[1] - r[1] * c[0],
    ];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len > f32::EPSILON {
        [n[0] / len, n[1] / len, n[2] / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// True when the frame normal is (near) the patient z axis — the case the
/// axis-aligned voxel reconstruction handles exactly.
fn is_axial(iop: [f32; 6]) -> bool {
    slice_normal(iop)[2].abs() > 0.99
}

fn nx_ny_nz(nx: usize, ny: usize, nz: usize) -> usize {
    nx.saturating_mul(ny).saturating_mul(nz)
}

/// Distinct fallback colors for segments lacking Recommended Display CIELab.
fn fallback_color(index: usize) -> Color32 {
    const PALETTE: [Color32; 8] = [
        Color32::from_rgb(255, 96, 96),
        Color32::from_rgb(96, 200, 96),
        Color32::from_rgb(96, 160, 255),
        Color32::from_rgb(255, 200, 64),
        Color32::from_rgb(200, 96, 255),
        Color32::from_rgb(64, 220, 220),
        Color32::from_rgb(255, 140, 64),
        Color32::from_rgb(180, 180, 180),
    ];
    PALETTE[index % PALETTE.len()]
}

/// Convert a DICOM Recommended Display CIELab triple (three 16-bit values) to
/// sRGB. Encoding per PS3.3 C.10.7.1.1: L* ∈ [0,100], a*/b* ∈ [-128,127].
fn cielab_to_rgb(l16: u16, a16: u16, b16: u16) -> Color32 {
    let l = (l16 as f32 / 65535.0) * 100.0;
    let a = (a16 as f32 / 65535.0) * 255.0 - 128.0;
    let b = (b16 as f32 / 65535.0) * 255.0 - 128.0;

    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let inv = |t: f32| {
        let t3 = t * t * t;
        if t3 > 0.008856 {
            t3
        } else {
            (t - 16.0 / 116.0) / 7.787
        }
    };
    // D65 reference white.
    let x = inv(fx) * 0.95047;
    let y = inv(fy);
    let z = inv(fz) * 1.08883;

    let r = x * 3.2406 + y * -1.5372 + z * -0.4986;
    let g = x * -0.9689 + y * 1.8758 + z * 0.0415;
    let bl = x * 0.0557 + y * -0.2040 + z * 1.0570;
    let gamma = |c: f32| {
        let c = c.clamp(0.0, 1.0);
        let v = if c <= 0.0031308 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(gamma(r), gamma(g), gamma(bl))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cielab_white_is_white() {
        // L*=100, a*=b*=0 → white. a*=0 → a16 = 128/255*65535; b* likewise.
        let a16 = ((128.0_f32 / 255.0) * 65535.0).round() as u16;
        let rgb = cielab_to_rgb(65535, a16, a16);
        assert!(
            rgb.r() > 250 && rgb.g() > 250 && rgb.b() > 250,
            "got {rgb:?}"
        );
    }

    #[test]
    fn cielab_black_is_black() {
        let a16 = ((128.0_f32 / 255.0) * 65535.0).round() as u16;
        let rgb = cielab_to_rgb(0, a16, a16);
        assert!(rgb.r() < 5 && rgb.g() < 5 && rgb.b() < 5, "got {rgb:?}");
    }

    // End-to-end decode check against a real SEG file. No-op unless
    // SEG_TEST_FILE points at a DICOM SEG on disk, so it never runs in CI but is
    // handy for validating against clinical data locally.
    #[test]
    fn parse_real_seg_file() {
        let Ok(path) = std::env::var("SEG_TEST_FILE") else {
            return;
        };
        let obj = dicom_object::open_file(&path).expect("open seg file");
        let parsed = parse_seg_instance(&obj).expect("parse seg");
        assert!(!parsed.segments.is_empty(), "no segments decoded");
        for s in &parsed.segments {
            let occ = s.occupancy.iter().filter(|&&v| v).count();
            let (nz, ny, nx) = s.dims;
            eprintln!(
                "segment '{}' dims=({nz},{ny},{nx}) occupied={occ} origin={:?} spacing={:?}",
                s.label, s.origin_patient_mm, s.spacing
            );
            assert!(occ > 0, "segment '{}' has no occupied voxels", s.label);
            // Cropped grid must be small (bounding-box + margin), not full frame.
            assert!(nx < 256 && ny < 256, "grid not cropped: ({nz},{ny},{nx})");
        }
        eprintln!("source series: {:?}", parsed.source_series_uids);
    }
}
