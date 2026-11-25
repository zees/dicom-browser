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

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};
use egui::Color32;

use crate::backend::DicomBackend;
use crate::dicomhelper::seg_geometry;
use crate::model::{
    ImageVolume, RawFrame, SegMask, Structure3D, StructureGeometry, StructureSource,
};

use super::series_worker::decode_instance;
use super::types::TaskResult;

// ── DICOM tags ────────────────────────────────────────────────────────────────
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

const TS_RLE_LOSSLESS: &str = "1.2.840.10008.1.2.5";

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
    /// Series Instance UID (0020,000E) of the SEG instance itself — the grouping
    /// key for segments, so multiple instances of one SEG series form one group.
    pub(super) series_uid: String,
    /// Series Description (0008,103E) of the SEG instance, if any.
    pub(super) series_description: String,
    /// Frame of Reference UID (0020,0052) the segments are in; empty when
    /// absent.
    pub(super) frame_of_reference_uid: String,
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
    let shared_iop = shared.as_ref().and_then(seg_geometry::plane_orientation);
    let shared_measures = shared.as_ref().and_then(seg_geometry::pixel_measures);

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
    let frame_len = rows * cols;
    let px = seg_pixel_bytes(obj, frame_len, nframes, fractional)?;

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
        let ipp = item.and_then(seg_geometry::plane_position);
        let seg_num = item.and_then(referenced_segment_number).unwrap_or(1);
        if iop.is_none() {
            iop = item.and_then(seg_geometry::plane_orientation);
        }
        if measures.is_none() {
            measures = item.and_then(seg_geometry::pixel_measures);
        }
        frame_infos.push(ipp.map(|ipp| FrameInfo { ipp, seg_num }));
    }

    let iop = iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let (row_sp, col_sp, slice_sp_hint) = measures.unwrap_or((1.0, 1.0, None));
    if !is_axial(iop) {
        debug!("SEG: non-axial ImageOrientationPatient {iop:?} — reconstruction is approximate");
    }
    let col_dir = [iop[0], iop[1], iop[2]];
    let row_dir = [iop[3], iop[4], iop[5]];

    // Slice spacing: measured from the frame planes along the frame normal
    // (plan-76: a header value that disagrees with the positions is reported,
    // not used); the explicit hint only for a single plane.
    let normal = slice_normal(iop);
    let mut ws: Vec<f32> = frame_infos
        .iter()
        .flatten()
        .map(|fi| dot(fi.ipp, normal))
        .collect();
    if ws.is_empty() {
        return Err("no frame plane positions".to_owned());
    }
    ws.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    ws.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
    let planes = SegPlanes::measure(&ws, slice_sp_hint);
    let dz = planes.grid_step_mm;

    // Collect each occupied voxel's true patient position per segment,
    // honouring the frame IOP (so e.g. FFS `col_dir = −x` is placed, not
    // mirrored). SEG frames are typically stored at the full source-image
    // resolution (e.g. 1024²) while a segment occupies a tiny region, so we
    // keep only the occupied voxels and grid each segment to its own bounding
    // box below — the full grid would blow past the SDF voxel budget for a
    // handful of voxels.
    use std::collections::BTreeMap;
    let mut seg_voxels: BTreeMap<i32, Vec<[f32; 3]>> = BTreeMap::new();

    for (f, info) in frame_infos.iter().enumerate() {
        let Some(info) = info else { continue };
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
                let r = (p / cols) as f32;
                let c = (p % cols) as f32;
                let at = voxel_patient_mm(info.ipp, col_dir, row_dir, row_sp, col_sp, r, c);
                // An uneven plane stack is gridded finer than its thick zones:
                // a frame fills every grid plane of its own band (repeated,
                // never interpolated), so no zone leaves holes.
                for shift in planes.band_shifts(dot(info.ipp, normal)) {
                    voxels.push(std::array::from_fn(|i| at[i] + shift * normal[i]));
                }
            }
        }
    }

    let spacing_xyz = axis_aligned_spacing(iop, row_sp, col_sp, dz);
    let mut segments = Vec::new();
    for (seg_num, voxels) in seg_voxels {
        if voxels.is_empty() {
            continue;
        }
        let Some(grid) = build_axis_aligned_grid(&voxels, spacing_xyz) else {
            warn!("SEG: segment {seg_num} grid too large or degenerate — skipping");
            continue;
        };

        let (label, color) = segment_meta.get(&seg_num).cloned().unwrap_or_else(|| {
            (
                format!("Segment {seg_num}"),
                fallback_color(seg_num as usize),
            )
        });
        debug!(
            "SEG: segment {seg_num} '{label}' voxels={} dims={:?} spacing_xyz={spacing_xyz:?} origin={:?}",
            voxels.len(),
            grid.dims,
            grid.origin_patient_mm,
        );
        segments.push(ParsedSegment {
            label,
            color,
            origin_patient_mm: grid.origin_patient_mm,
            spacing: (spacing_xyz[2], spacing_xyz[1], spacing_xyz[0]),
            dims: grid.dims,
            occupancy: grid.occupancy,
        });
    }

    let seg_study_uid = prim_str(obj, TAG_STUDY_INSTANCE_UID);
    let source_series_uids = parse_source_series(obj, &seg_study_uid);

    Ok(ParsedSegInstance {
        segments,
        source_series_uids,
        series_uid: prim_str(obj, TAG_SERIES_INSTANCE_UID),
        series_description: prim_str(obj, TAG_SERIES_DESCRIPTION),
        frame_of_reference_uid: prim_str(obj, TAG_FRAME_OF_REFERENCE_UID),
    })
}

// ── Pixel data ───────────────────────────────────────────────────────────────

/// The SEG's Pixel Data in native layout: BINARY frames bit-packed back to
/// back (LSB first, a frame need not start on a byte boundary), FRACTIONAL one
/// byte per pixel. Encapsulated data is decoded: RLE Lossless here, since its
/// frames are each padded to whole bytes, anything else by dicom-pixeldata.
fn seg_pixel_bytes(
    obj: &DefaultDicomObject,
    frame_len: usize,
    nframes: usize,
    fractional: bool,
) -> Result<Vec<u8>, String> {
    let elem = obj
        .element_opt(TAG_PIXEL_DATA)
        .ok()
        .flatten()
        .ok_or("missing PixelData")?;
    let Some(fragments) = elem.value().fragments() else {
        return elem
            .to_bytes()
            .map(|b| b.into_owned())
            .map_err(|e| format!("read PixelData: {e}"));
    };
    let ts = obj.meta().transfer_syntax().trim_end_matches('\0').trim();
    if ts != TS_RLE_LOSSLESS {
        use dicom_pixeldata::PixelDecoder as _;
        return obj
            .decode_pixel_data()
            .map(|d| d.data().to_vec())
            .map_err(|e| format!("decode PixelData ({ts}): {e}"));
    }
    if fragments.len() < nframes {
        warn!(
            "SEG: {} RLE fragments for {nframes} frames — missing frames stay empty",
            fragments.len()
        );
    }
    let frame_bytes = if fractional {
        frame_len
    } else {
        frame_len.div_ceil(8)
    };
    let mut out = vec![
        0u8;
        if fractional {
            frame_len * nframes
        } else {
            (frame_len * nframes).div_ceil(8)
        }
    ];
    for (f, frag) in fragments.iter().take(nframes).enumerate() {
        let frame = decode_rle_frame(frag, frame_bytes).map_err(|e| format!("frame {f}: {e}"))?;
        if fractional || frame_len.is_multiple_of(8) {
            out[f * frame_bytes..][..frame_bytes].copy_from_slice(&frame);
        } else {
            for p in 0..frame_len {
                if (frame[p >> 3] >> (p & 7)) & 1 == 1 {
                    let bit = f * frame_len + p;
                    out[bit >> 3] |= 1 << (bit & 7);
                }
            }
        }
    }
    Ok(out)
}

/// Decode one RLE Lossless frame (PS3.5 Annex G) holding a single segment —
/// the case for 1- and 8-bit single-sample SEG frames — to exactly `len`
/// bytes (a short segment is zero-padded, an overlong one truncated).
pub(super) fn decode_rle_frame(frag: &[u8], len: usize) -> Result<Vec<u8>, String> {
    let u32_at = |o: usize| {
        frag.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let segments = u32_at(0).ok_or("RLE header truncated")?;
    if segments != 1 {
        return Err(format!("RLE frame has {segments} segments, expected 1"));
    }
    let mut i = u32_at(4).ok_or("RLE header truncated")?;
    let mut out = Vec::with_capacity(len);
    while out.len() < len && i < frag.len() {
        let n = frag[i] as i8;
        i += 1;
        if n >= 0 {
            let end = (i + n as usize + 1).min(frag.len());
            out.extend_from_slice(&frag[i..end]);
            i = end;
        } else if n != -128 {
            if let Some(&b) = frag.get(i) {
                out.extend(std::iter::repeat_n(b, (1 - n as isize) as usize));
            }
            i += 1;
        }
    }
    out.resize(len, 0);
    Ok(out)
}

// ── Patient-axis-aligned voxel placement ─────────────────────────────────────

/// Patient-mm centre of the pixel at (row `r`, column `c`) of a frame located
/// at `ipp`, per PS3.3 C.7.6.2.1.1: `ipp + c·col_sp·col_dir + r·row_sp·row_dir`.
/// How a SEG's frame planes are spaced along the frame normal.
struct SegPlanes {
    /// Step of the mask grid along the normal (mm).
    grid_step_mm: f32,
    /// For an uneven stack: the sorted distinct plane offsets, whose bands
    /// (halfway to each neighbour) each frame fills. `None` when even.
    uneven: Option<Vec<f32>>,
}

impl SegPlanes {
    /// From the sorted, de-duplicated plane offsets `ws`. Even stacks take the
    /// mean step (which averages out IPP jitter); the hint is used only when
    /// there is no step to measure.
    fn measure(ws: &[f32], hint: Option<f32>) -> Self {
        let gaps: Vec<f32> = ws.windows(2).map(|w| w[1] - w[0]).collect();
        let hint = hint.filter(|v| v.is_finite() && *v > 0.0);
        let Some((lo, hi)) = gaps.iter().fold(None, |acc: Option<(f32, f32)>, &g| {
            Some(acc.map_or((g, g), |(a, b)| (a.min(g), b.max(g))))
        }) else {
            return Self {
                grid_step_mm: hint.unwrap_or(1.0),
                uneven: None,
            };
        };
        let mean = (ws[ws.len() - 1] - ws[0]) / gaps.len() as f32;
        let tol = 0.05_f32.max(0.01 * mean);
        let even = hi - lo <= tol;
        if even {
            if let Some(h) = hint
                && (h - mean).abs() > tol
            {
                warn!(
                    "SEG: SpacingBetweenSlices says {h:.3} mm but the frame planes are \
                     {mean:.3} mm apart — using the positions"
                );
            }
            return Self {
                grid_step_mm: mean,
                uneven: None,
            };
        }
        // At least as fine as the finest gap, evenly dividing the span so both
        // outer planes sit on the grid: every band then holds at least one grid
        // plane, and every placed voxel lies exactly on one.
        let span = ws[ws.len() - 1] - ws[0];
        let n = ((span / lo) - 1e-3).ceil().max(1.0);
        let step = span / n;
        warn!(
            "SEG: frame planes are unevenly spaced ({lo:.3}–{hi:.3} mm) — gridding the mask at \
             {step:.3} mm, each frame filling its own band"
        );
        Self {
            grid_step_mm: step,
            uneven: Some(ws.to_vec()),
        }
    }

    /// Offsets (mm along the normal) at which a voxel of the frame plane at `w`
    /// is placed: `[0]` for an even stack; for an uneven one, onto every grid
    /// plane (`ws[0] + k·step`) of the frame's band — halfway to each
    /// neighbour, the lower boundary included. Values are repeated, never
    /// interpolated.
    fn band_shifts(&self, w: f32) -> Vec<f32> {
        const EPS: f32 = 1e-4;
        let Some(ws) = &self.uneven else {
            return vec![0.0];
        };
        let n = ws.len();
        let i = ws
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1 - w).abs().total_cmp(&(b.1 - w).abs()))
            .map_or(0, |(i, _)| i);
        let lo = if i > 0 {
            0.5 * (ws[i - 1] + ws[i])
        } else {
            ws[0]
        };
        let hi = if i + 1 < n {
            0.5 * (ws[i] + ws[i + 1])
        } else {
            ws[n - 1] + 2.0 * EPS
        };
        let (g0, step) = (ws[0], self.grid_step_mm);
        let mut k = (((lo - g0) / step) - EPS).ceil().max(0.0) as usize;
        let mut out = Vec::new();
        while g0 + k as f32 * step < hi - EPS {
            out.push(g0 + k as f32 * step - w);
            k += 1;
        }
        out
    }
}

fn voxel_patient_mm(
    ipp: [f32; 3],
    col_dir: [f32; 3],
    row_dir: [f32; 3],
    row_sp: f32,
    col_sp: f32,
    r: f32,
    c: f32,
) -> [f32; 3] {
    [
        ipp[0] + c * col_sp * col_dir[0] + r * row_sp * row_dir[0],
        ipp[1] + c * col_sp * col_dir[1] + r * row_sp * row_dir[1],
        ipp[2] + c * col_sp * col_dir[2] + r * row_sp * row_dir[2],
    ]
}

/// Grid spacing per patient axis `[x, y, z]`: the column / row / slice
/// spacings are each assigned to the patient axis their direction cosine is
/// (near-)aligned with. Exact for axis-aligned orientations; an approximation
/// for oblique frames. Falls back to the canonical col→x, row→y, slice→z
/// assignment on a degenerate IOP.
fn axis_aligned_spacing(iop: [f32; 6], row_sp: f32, col_sp: f32, slice_sp: f32) -> [f32; 3] {
    let argmax = |v: [f32; 3]| -> usize {
        let a = [v[0].abs(), v[1].abs(), v[2].abs()];
        if a[0] >= a[1] && a[0] >= a[2] {
            0
        } else if a[1] >= a[2] {
            1
        } else {
            2
        }
    };
    let mut sp = [0.0f32; 3];
    sp[argmax([iop[0], iop[1], iop[2]])] = col_sp;
    sp[argmax([iop[3], iop[4], iop[5]])] = row_sp;
    sp[argmax(slice_normal(iop))] = slice_sp;
    if sp.iter().all(|&v| v > 0.0) {
        sp
    } else {
        [col_sp, row_sp, slice_sp]
    }
}

/// A segment's occupancy resampled onto a patient-axis-aligned grid.
struct AxisAlignedGrid {
    /// Patient-mm centre of voxel (0,0,0): the minimum occupied patient corner
    /// minus the one-voxel margin.
    origin_patient_mm: [f32; 3],
    /// (nz, ny, nx).
    dims: (usize, usize, usize),
    occupancy: Vec<bool>,
}

/// Resample occupied voxel centres (patient mm) onto a patient-axis-aligned
/// grid: origin at the per-axis minimum, voxel index `round((p − origin) /
/// spacing)`. Increasing index therefore always means increasing patient
/// coordinate regardless of the source frame orientation — a sign-flipped axis
/// (e.g. FFS `col_dir = −x`) simply reverses the index order. Returns `None`
/// for empty/degenerate input or a grid beyond the voxel budget.
fn build_axis_aligned_grid(voxels: &[[f32; 3]], spacing_xyz: [f32; 3]) -> Option<AxisAlignedGrid> {
    // One-voxel empty border so the iso-surface closes and the distance
    // transform always has an "outside" reference voxel.
    const MARGIN: usize = 1;
    // NaN spacings must fail this check too, hence the negated `>`.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    if voxels.is_empty() || spacing_xyz.iter().any(|&s| !(s > 0.0)) {
        return None;
    }

    let mut lo = [f32::INFINITY; 3];
    for v in voxels {
        for i in 0..3 {
            lo[i] = lo[i].min(v[i]);
        }
    }
    if lo.iter().any(|v| !v.is_finite()) {
        return None;
    }

    let index_of = |v: &[f32; 3]| -> [usize; 3] {
        let mut idx = [0usize; 3];
        for i in 0..3 {
            idx[i] = ((v[i] - lo[i]) / spacing_xyz[i]).round().max(0.0) as usize + MARGIN;
        }
        idx
    };

    let mut hi = [0usize; 3];
    for v in voxels {
        let idx = index_of(v);
        for i in 0..3 {
            hi[i] = hi[i].max(idx[i]);
        }
    }
    let (nx, ny, nz) = (hi[0] + 1 + MARGIN, hi[1] + 1 + MARGIN, hi[2] + 1 + MARGIN);
    let total = nx_ny_nz(nx, ny, nz);
    if total == 0 || total > MAX_MASK_VOXELS {
        return None;
    }

    let mut occupancy = vec![false; total];
    for v in voxels {
        let [xi, yi, zi] = index_of(v);
        occupancy[zi * ny * nx + yi * nx + xi] = true;
    }

    Some(AxisAlignedGrid {
        origin_patient_mm: [
            lo[0] - MARGIN as f32 * spacing_xyz[0],
            lo[1] - MARGIN as f32 * spacing_xyz[1],
            lo[2] - MARGIN as f32 * spacing_xyz[2],
        ],
        dims: (nz, ny, nx),
        occupancy,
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
    out.sort_by(|a, b| b.image_like.cmp(&a.image_like).then(b.count.cmp(&a.count)));
    out
}

/// True for standard image storage SOP classes (CT/MR/PT/…), false for RT
/// objects (RTSTRUCT/RTPLAN/RTDOSE), SEG, Raw Data, registrations, SR/KOS,
/// presentation states, etc.
pub(super) fn is_image_sop_class(uid: &str) -> bool {
    const NON_IMAGE: [&str; 6] = [
        "1.2.840.10008.5.1.4.1.1.66",   // Raw Data (vendor payloads, no pixels)
        "1.2.840.10008.5.1.4.1.1.66.1", // Spatial Registration
        "1.2.840.10008.5.1.4.1.1.66.2", // Spatial Fiducials
        "1.2.840.10008.5.1.4.1.1.66.3", // Deformable Spatial Registration
        "1.2.840.10008.5.1.4.1.1.66.4", // Segmentation
        "1.2.840.10008.5.1.4.1.1.67",   // Real World Value Mapping
    ];
    const NON_IMAGE_FAMILIES: [&str; 4] = [
        "1.2.840.10008.5.1.4.1.1.11.",  // Presentation States
        "1.2.840.10008.5.1.4.1.1.88.",  // Structured Reports, KOS
        "1.2.840.10008.5.1.4.1.1.104.", // Encapsulated documents
        "1.2.840.10008.5.1.4.1.1.481.", // RT objects (RT Image included: not a stack)
    ];
    uid.starts_with("1.2.840.10008.5.1.4.1.1.")
        && !NON_IMAGE.contains(&uid)
        && !NON_IMAGE_FAMILIES.iter().any(|f| uid.starts_with(f))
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

    /// A one-segment RLE frame: 64-byte header, then `body`.
    fn rle_frame(body: &[u8]) -> Vec<u8> {
        let mut f = vec![0u8; 64];
        f[0..4].copy_from_slice(&1u32.to_le_bytes());
        f[4..8].copy_from_slice(&64u32.to_le_bytes());
        f.extend_from_slice(body);
        f
    }

    #[test]
    fn rle_frame_decodes_literal_and_replicate_runs() {
        // 2 literal bytes, then 0xAA ×4, then a no-op (-128), then 1 literal.
        let frag = rle_frame(&[1, 0x01, 0x02, (-3i8) as u8, 0xAA, 0x80, 0, 0x07]);
        assert_eq!(
            decode_rle_frame(&frag, 7).unwrap(),
            vec![0x01, 0x02, 0xAA, 0xAA, 0xAA, 0xAA, 0x07]
        );
        // Short data is zero-padded to the frame length.
        assert_eq!(decode_rle_frame(&frag, 9).unwrap()[7..], [0, 0]);
    }

    #[test]
    fn rle_frame_rejects_multi_segment_frames() {
        let mut frag = rle_frame(&[]);
        frag[0..4].copy_from_slice(&2u32.to_le_bytes());
        assert!(decode_rle_frame(&frag, 4).is_err());
    }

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

    #[test]
    fn voxel_patient_mm_follows_iop() {
        let ipp = [100.0, 20.0, 5.0];
        // FFS: columns advance along −x.
        let p = voxel_patient_mm(ipp, [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], 2.0, 0.5, 3.0, 4.0);
        assert_eq!(p, [100.0 - 4.0 * 0.5, 20.0 + 3.0 * 2.0, 5.0]);
    }

    #[test]
    fn even_seg_planes_use_their_measured_step() {
        let p = SegPlanes::measure(&[0.0, 2.99, 6.01, 9.0], Some(5.0));
        assert!((p.grid_step_mm - 3.0).abs() < 1e-4);
        assert!(p.uneven.is_none());
        assert_eq!(p.band_shifts(6.01), vec![0.0]);
        // A single plane has nothing to measure: the hint stands.
        assert_eq!(SegPlanes::measure(&[4.0], Some(2.5)).grid_step_mm, 2.5);
    }

    #[test]
    fn uneven_seg_planes_fill_their_own_band() {
        // 5 mm, then 3 mm: 16 mm span on a grid at most 3 mm fine -> 6 steps.
        let ws = [0.0, 5.0, 10.0, 13.0, 16.0];
        let p = SegPlanes::measure(&ws, Some(5.0));
        let step = p.grid_step_mm;
        assert!((step - 16.0 / 6.0).abs() < 1e-5);
        // Every grid plane is filled by exactly one frame, exactly on the
        // grid: no holes, no collisions.
        let mut hits = vec![0; 7];
        for w in ws {
            for shift in p.band_shifts(w) {
                let k = (w + shift) / step;
                assert!((k - k.round()).abs() < 1e-3, "off grid: {}", w + shift);
                hits[k.round() as usize] += 1;
            }
        }
        assert_eq!(hits, vec![1; 7]);
        // The 5 mm plane owns [2.5, 7.5): grid planes 2.67 and 5.33.
        assert_eq!(p.band_shifts(5.0).len(), 2);
    }

    #[test]
    fn axis_aligned_spacing_assigns_by_direction() {
        // HFS: col→x, row→y, slice→z.
        let hfs = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        assert_eq!(axis_aligned_spacing(hfs, 2.0, 0.5, 3.0), [0.5, 2.0, 3.0]);
        // FFS: signs don't matter, only the axis each cosine lies on.
        let ffs = [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        assert_eq!(axis_aligned_spacing(ffs, 2.0, 0.5, 3.0), [0.5, 2.0, 3.0]);
        // Decubitus-like: columns along +y, rows along +x.
        let dec = [0.0, 1.0, 0.0, 1.0, 0.0, 0.0];
        assert_eq!(axis_aligned_spacing(dec, 2.0, 0.5, 3.0), [2.0, 0.5, 3.0]);
    }

    /// FFS frames (`col_dir = −x`, `normal = −z`) must resample onto a grid
    /// where increasing index means increasing patient coordinate, with the
    /// origin at the minimum patient corner — not mirrored.
    #[test]
    fn ffs_frames_resample_to_patient_axis_grid() {
        let iop = [-1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0];
        let col_dir = [iop[0], iop[1], iop[2]];
        let row_dir = [iop[3], iop[4], iop[5]];
        let (row_sp, col_sp, dz) = (1.0, 1.0, 2.0);
        let voxels = vec![
            // frame at z = 10: pixel (r 0, c 0) → [50, 20, 10]
            voxel_patient_mm(
                [50.0, 20.0, 10.0],
                col_dir,
                row_dir,
                row_sp,
                col_sp,
                0.0,
                0.0,
            ),
            // frame at z = 10: pixel (r 1, c 2) → [48, 21, 10]
            voxel_patient_mm(
                [50.0, 20.0, 10.0],
                col_dir,
                row_dir,
                row_sp,
                col_sp,
                1.0,
                2.0,
            ),
            // frame at z = 8: pixel (r 0, c 0) → [50, 20, 8]
            voxel_patient_mm(
                [50.0, 20.0, 8.0],
                col_dir,
                row_dir,
                row_sp,
                col_sp,
                0.0,
                0.0,
            ),
        ];
        let sp = axis_aligned_spacing(iop, row_sp, col_sp, dz);
        assert_eq!(sp, [1.0, 1.0, 2.0]);

        let grid = build_axis_aligned_grid(&voxels, sp).expect("grid");
        // Min patient corner [48, 20, 8] minus the one-voxel margin.
        assert_eq!(grid.origin_patient_mm, [47.0, 19.0, 6.0]);
        let (nz, ny, nx) = grid.dims;
        assert_eq!((nz, ny, nx), (4, 4, 5));

        // Column 2 (patient x = 48) lands at the *low* x index, column 0
        // (x = 50) at the high one — the FFS mirror undone.
        let at = |z: usize, y: usize, x: usize| grid.occupancy[z * ny * nx + y * nx + x];
        assert!(at(2, 1, 3), "[50,20,10] should sit at (z2, y1, x3)");
        assert!(at(2, 2, 1), "[48,21,10] should sit at (z2, y2, x1)");
        assert!(at(1, 1, 3), "[50,20,8] should sit at (z1, y1, x3)");
        assert_eq!(grid.occupancy.iter().filter(|&&v| v).count(), 3);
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
