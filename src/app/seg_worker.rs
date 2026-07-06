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
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_DERIVATION_IMAGE_SEQ: Tag = Tag(0x0008, 0x9124);
const TAG_SOURCE_IMAGE_SEQ: Tag = Tag(0x0008, 0x2112);
const TAG_REFERENCED_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);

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
    let mut source_series: Vec<String> = Vec::new();
    let mut series_description = String::new();
    for obj in &seg_objects {
        if series_description.is_empty() {
            series_description = prim_str(obj, TAG_SERIES_DESCRIPTION);
        }
        match parse_seg_instance(obj) {
            Ok(parsed) => {
                for s in parsed.source_series_uids {
                    if !s.is_empty() && !source_series.contains(&s) {
                        source_series.push(s);
                    }
                }
                parsed_segments.extend(parsed.segments);
            }
            Err(e) => warn!("SEG: skipping instance: {e}"),
        }
    }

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
    let _ = tx.send(TaskResult::SeriesViewerDone { tab_idx });
    ctx.request_repaint();
}

fn fail(tx: &mpsc::Sender<TaskResult>, ctx: &egui::Context, tab_idx: usize, error: String) {
    let _ = tx.send(TaskResult::SeriesViewerError { tab_idx, error });
    ctx.request_repaint();
}

// ── Parsed intermediate types ───────────────────────────────────────────────────

/// One segment decoded off a single SEG instance, in patient-space geometry
/// (not yet shifted to the MPR-local origin).
struct ParsedSegment {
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

struct ParsedSegInstance {
    segments: Vec<ParsedSegment>,
    source_series_uids: Vec<String>,
}

// ── SEG instance parsing ─────────────────────────────────────────────────────────

fn parse_seg_instance(obj: &DefaultDicomObject) -> Result<ParsedSegInstance, String> {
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
    let nz = zs.len();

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

    // Pad the grid with a one-voxel empty border on every side so the
    // reconstructed iso-surface closes even where a segment touches a frame
    // edge, and so the distance transform always has an "outside" reference.
    let (pnx, pny, pnz) = (cols + 2, rows + 2, nz + 2);
    let total_voxels = nx_ny_nz(pnx, pny, pnz);
    if total_voxels == 0 || total_voxels > MAX_MASK_VOXELS {
        return Err(format!("segment grid too large ({total_voxels} voxels)"));
    }
    let origin_patient_mm = [anchor.ipp[0] - col_sp, anchor.ipp[1] - row_sp, z0 - dz];

    let plane_index = |z: f32| -> usize {
        // +1 for the padding offset; clamp inside the padded interior.
        (((z - z0) / dz).round() as i64 + 1).clamp(1, pnz as i64 - 2) as usize
    };

    // One occupancy grid per referenced segment number.
    use std::collections::BTreeMap;
    let mut grids: BTreeMap<i32, Vec<bool>> = BTreeMap::new();

    for (f, info) in frame_infos.iter().enumerate() {
        let Some(info) = info else { continue };
        let z = plane_index(info.ipp[2]);
        let grid = grids
            .entry(info.seg_num)
            .or_insert_with(|| vec![false; total_voxels]);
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
                // Map source pixel (row, col) into the padded grid (+1, +1).
                let row = p / cols;
                let col = p % cols;
                grid[z * pny * pnx + (row + 1) * pnx + (col + 1)] = true;
            }
        }
    }

    let mut segments = Vec::new();
    for (seg_num, occupancy) in grids {
        if !occupancy.iter().any(|&v| v) {
            continue;
        }
        let (label, color) = segment_meta.get(&seg_num).cloned().unwrap_or_else(|| {
            (
                format!("Segment {seg_num}"),
                fallback_color(seg_num as usize),
            )
        });
        segments.push(ParsedSegment {
            label,
            color,
            origin_patient_mm,
            spacing: (dz, row_sp, col_sp),
            dims: (pnz, pny, pnx),
            occupancy,
        });
    }

    let source_series_uids = parse_source_series(obj);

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

fn parse_source_series(obj: &DefaultDicomObject) -> Vec<String> {
    let mut out = Vec::new();
    // Preferred: top-level Referenced Series Sequence.
    for item in sequence_items(obj, TAG_REFERENCED_SERIES_SEQ) {
        let s = prim_str(&item, TAG_SERIES_INSTANCE_UID);
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    // Fallback signal: per-frame Derivation Image → Source Image references
    // exist even when Referenced Series Sequence is absent; their presence is
    // logged but series resolution then relies on same-study lookup.
    if out.is_empty() {
        let has_derivation = sequence_items(obj, TAG_PER_FRAME_FG_SEQ).iter().any(|it| {
            seq_item0(it, TAG_DERIVATION_IMAGE_SEQ)
                .and_then(|d| seq_item0(&d, TAG_SOURCE_IMAGE_SEQ))
                .and_then(|s| {
                    let u = prim_str(&s, TAG_REFERENCED_SOP_INSTANCE_UID);
                    (!u.is_empty()).then_some(())
                })
                .is_some()
        });
        if has_derivation {
            debug!("SEG: source images referenced only via Derivation Image Sequence");
        }
    }
    out
}

// ── Source volume resolution ─────────────────────────────────────────────────────

/// Try each candidate source series in the same study; return the first that
/// yields a decodable gray volume, plus that volume's origin (patient mm) and
/// the source images' window (center, width) if present.
type SourceVolume = ([f32; 3], ImageVolume, Option<(f64, f64)>);
fn load_source_volume(
    backend: &Arc<dyn DicomBackend>,
    study_uid: &str,
    source_series: &[String],
) -> Option<SourceVolume> {
    for series in source_series {
        let mut frames: Vec<RawFrame> = Vec::new();
        let mut spacing_mm = None;
        let mut iop = None;
        let mut modality = None;
        let mut window = None;

        let res = backend.get_series_objects(study_uid, series, &mut |obj| {
            if let Ok(decoded) = decode_instance(obj) {
                spacing_mm = spacing_mm.or(decoded.spacing_mm);
                iop = iop.or(decoded.iop);
                modality = modality.clone().or(decoded.modality.clone());
                window = window.or(decoded.window);
                frames.extend(decoded.frames);
            }
        });
        if res.is_err() || frames.is_empty() {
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

/// Build an empty (all-zero) volume that spans the union of all segment grids,
/// used when the source image set cannot be resolved.
fn synthesize_empty_volume(segments: &[ParsedSegment]) -> ImageVolume {
    use ndarray::Array3;
    // Use the largest single segment grid as the canvas (segments from one SEG
    // instance share a grid; multi-instance SEGs fall back to the first).
    let s = segments
        .iter()
        .max_by_key(|s| s.dims.0 * s.dims.1 * s.dims.2)
        .expect("non-empty segments");
    let (nz, ny, nx) = s.dims;
    let data = Array3::<f32>::zeros([nz, ny, nx]);
    ImageVolume {
        data,
        spacing: s.spacing,
        origin: s.origin_patient_mm,
        iop: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        modality: Some("SEG".to_owned()),
    }
}

// ── Materialization to MPR-local structures ──────────────────────────────────────

fn materialize_segments(parsed: Vec<ParsedSegment>, volume_origin: [f32; 3]) -> Vec<Structure3D> {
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
}
