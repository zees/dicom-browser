use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use dicom_core::Tag;
use log::warn;
use ndarray::Array3;

use crate::backend::DicomBackend;
use crate::model::{Colormap, DecodedDose, DoseColorStop, ImageVolume, OverlayLayer, RtDoseInfo};

use egui::Color32;

use super::types::TaskResult;

// ── DICOM tags ────────────────────────────────────────────────────────────────
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_DOSE_GRID_SCALING: Tag = Tag(0x3004, 0x000E);
const TAG_GRID_FRAME_OFFSET_VEC: Tag = Tag(0x3004, 0x000C);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_DOSE_COMMENT: Tag = Tag(0x3004, 0x0006);

// ── Public entry points ───────────────────────────────────────────────────────

/// Load an RT Dose instance and send its pixel grid as a `DoseOverlayReady`
/// result for the given MPR viewer tab.
///
/// Runs entirely on the calling thread; meant to be spawned with
/// `std::thread::spawn` in parallel with the RTSTRUCT loading thread.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_dose_overlay(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    match decode_dose(&backend, &study_uid, &series_uid, &sop_uid, &sop_class_uid) {
        Ok((decoded, dose_comment)) => {
            let label = if dose_comment.is_empty() {
                "RT Dose".to_owned()
            } else {
                dose_comment.clone()
            };
            let overlay = Box::new(dose_overlay_layer(&decoded, label));
            let _ = tx.send(TaskResult::DoseOverlayReady {
                tab_idx,
                overlay,
                dose_comment,
            });
        }
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_idx,
                error: format!("RT Dose load failed: {e}"),
            });
        }
    }
    ctx.request_repaint();
}

/// Load an RT Dose instance as the **primary** MPR volume (dose-only bundle,
/// no referenced RTSTRUCT available).  Sends the standard
/// `SeriesViewerSpacing` / `SeriesViewerIop` / `MprVolumeReady` results so
/// the existing MPR pipeline handles it without special-casing.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_dose_as_primary(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    match decode_dose(&backend, &study_uid, &series_uid, &sop_uid, &sop_class_uid) {
        Ok((decoded, dose_comment)) => {
            send_dose_as_primary(&tx, tab_idx, &decoded);
            if !dose_comment.is_empty() {
                let _ = tx.send(TaskResult::RtTabLabel {
                    tab_idx,
                    label: dose_comment,
                });
            }
        }
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_idx,
                error: format!("RT Dose load failed: {e}"),
            });
        }
    }
    ctx.request_repaint();
}

/// Deliver a decoded dose grid as the primary MPR volume via the standard
/// message sequence. Per the worker invariant, `SeriesViewerDone` must NOT be
/// sent for in-memory volumes.
fn send_dose_as_primary(tx: &mpsc::Sender<TaskResult>, tab_idx: usize, decoded: &DecodedDose) {
    let _ = tx.send(TaskResult::SeriesViewerSpacing {
        tab_idx,
        spacing_mm: decoded.volume.spacing,
    });
    let _ = tx.send(TaskResult::SeriesViewerIop {
        tab_idx,
        iop: decoded.iop,
    });
    let wc = (decoded.max_gy / 2.0) as f64;
    let ww = decoded.max_gy.max(1.0) as f64;
    let _ = tx.send(TaskResult::SeriesViewerWl { tab_idx, wc, ww });
    // `ImageVolume` is deliberately not `Clone`; rebuild it from parts (the
    // voxel array clone is the unavoidable cost of handing over ownership).
    let v = decoded.volume.as_ref();
    let _ = tx.send(TaskResult::MprVolumeReady {
        tab_idx,
        volume: ImageVolume {
            data: v.data.clone(),
            spacing: v.spacing,
            origin: v.origin,
            iop: v.iop,
            modality: v.modality.clone(),
        },
    });
}

/// Build the standard dose-wash overlay layer for a decoded (or combined) grid.
fn dose_overlay_layer(decoded: &DecodedDose, label: String) -> OverlayLayer {
    let max = decoded.max_gy.max(1.0);
    OverlayLayer {
        label,
        volume: Arc::clone(&decoded.volume),
        iop: decoded.iop,
        colormap: Colormap::Wash,
        alpha: 0.7,
        display_range: (0.1 * max, max),
        visible: true,
        dose_stops: default_dose_stops(max),
    }
}

// ── Dose selection (single or summed) ─────────────────────────────────────────

/// Load, combine, and deliver a dose selection for an MPR tab.
///
/// `selection` is the chosen subset of the bundle's doses together with their
/// indices into the viewer's `RtDoseSelection::available`. Grids already in
/// the tab's cache are passed in via `cached` and are not fetched again.
/// With `as_primary` the combined grid replaces the primary MPR volume
/// (dose-only tab); otherwise it is delivered as the dose-wash overlay.
pub(super) fn load_dose_selection(
    backend: Arc<dyn DicomBackend>,
    selection: Vec<(usize, RtDoseInfo)>,
    cached: HashMap<String, DecodedDose>,
    as_primary: bool,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let mut shown_indices: Vec<usize> = Vec::new();
    let mut grids: Vec<DecodedDose> = Vec::new();
    let mut newly_decoded: Vec<(String, DecodedDose)> = Vec::new();
    let mut shown_comments: Vec<String> = Vec::new();
    let mut fo_ref: Option<&str> = None;

    for (idx, info) in &selection {
        // Defence in depth: the dialog already blocks mixed frames of reference.
        if !info.frame_of_reference_uid.is_empty() {
            match fo_ref {
                None => fo_ref = Some(&info.frame_of_reference_uid),
                Some(f) if f != info.frame_of_reference_uid => {
                    let _ = tx.send(TaskResult::SeriesViewerError {
                        tab_idx,
                        error:
                            "Selected doses use different frames of reference and cannot be summed."
                                .to_owned(),
                    });
                    ctx.request_repaint();
                    return;
                }
                _ => {}
            }
        }
        let decoded = if let Some(hit) = cached.get(&info.sop_uid) {
            hit.clone()
        } else {
            match decode_dose(
                &backend,
                &info.study_uid,
                &info.series_uid,
                &info.sop_uid,
                &info.sop_class_uid,
            ) {
                Ok((decoded, _comment)) => {
                    newly_decoded.push((info.sop_uid.clone(), decoded.clone()));
                    decoded
                }
                Err(e) => {
                    warn!(
                        "[dose_worker] skipping dose {} in selection: {e}",
                        info.sop_uid
                    );
                    continue;
                }
            }
        };
        grids.push(decoded);
        shown_indices.push(*idx);
        shown_comments.push(info.dose_comment.clone());
    }

    if grids.is_empty() {
        let _ = tx.send(TaskResult::SeriesViewerError {
            tab_idx,
            error: "None of the selected RT Doses could be loaded.".to_owned(),
        });
        ctx.request_repaint();
        return;
    }

    let is_sum = grids.len() > 1;
    let combined = if is_sum {
        match combine_doses(&grids) {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: format!("RT Dose sum failed: {e}"),
                });
                ctx.request_repaint();
                return;
            }
        }
    } else {
        grids.remove(0)
    };

    // Tab/status label: sums are always named; a single dose keeps its
    // comment (empty comment → the tab label is left unchanged).
    let label = if is_sum {
        format!("Sum of {} doses", shown_indices.len())
    } else {
        shown_comments.first().cloned().unwrap_or_default()
    };

    let overlay = if as_primary {
        send_dose_as_primary(&tx, tab_idx, &combined);
        None
    } else {
        let overlay_label = if label.is_empty() {
            "RT Dose".to_owned()
        } else {
            label.clone()
        };
        Some(Box::new(dose_overlay_layer(&combined, overlay_label)))
    };

    let _ = tx.send(TaskResult::DoseSelectionReady {
        tab_idx,
        overlay,
        decoded: newly_decoded,
        shown_indices,
        label,
    });
    ctx.request_repaint();
}

// ── Dose grid combination ─────────────────────────────────────────────────────

const GRID_EPS: f32 = 1e-3;
/// Upper bound for the union grid; beyond this the spacing is coarsened.
const MAX_SUM_VOXELS: usize = 64 * 1024 * 1024;

fn same_grid(a: &DecodedDose, b: &DecodedDose) -> bool {
    let (av, bv) = (&a.volume, &b.volume);
    av.data.dim() == bv.data.dim()
        && (0..6).all(|i| (a.iop[i] - b.iop[i]).abs() < GRID_EPS)
        && (0..3).all(|i| (av.origin[i] - bv.origin[i]).abs() < GRID_EPS)
        && (av.spacing.0 - bv.spacing.0).abs() < GRID_EPS
        && (av.spacing.1 - bv.spacing.1).abs() < GRID_EPS
        && (av.spacing.2 - bv.spacing.2).abs() < GRID_EPS
}

/// Voxel-wise sum of ≥ 2 dose grids. Identical grids are added directly;
/// otherwise every grid is resampled onto an axis-aligned union grid.
fn combine_doses(grids: &[DecodedDose]) -> Result<DecodedDose, String> {
    if grids.len() < 2 {
        return Err("combine_doses requires at least two grids".to_owned());
    }

    if grids.iter().skip(1).all(|g| same_grid(&grids[0], g)) {
        let mut data = grids[0].volume.data.clone();
        for g in &grids[1..] {
            data += &g.volume.data;
        }
        let max_gy = data.iter().copied().fold(0.0_f32, f32::max);
        let volume = ImageVolume {
            data,
            spacing: grids[0].volume.spacing,
            origin: grids[0].volume.origin,
            iop: Some(grids[0].iop),
            modality: Some("RTDOSE".to_owned()),
        };
        return Ok(DecodedDose {
            volume: Arc::new(volume),
            iop: grids[0].iop,
            max_gy,
        });
    }

    resample_and_sum(grids)
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Patient-space AABB of a grid's voxel centres.
fn grid_bounds(g: &DecodedDose) -> ([f32; 3], [f32; 3]) {
    let v = &g.volume;
    let (nz, ny, nx) = v.data.dim();
    let (dz, dy, dx) = v.spacing;
    let col = [g.iop[0], g.iop[1], g.iop[2]];
    let row = [g.iop[3], g.iop[4], g.iop[5]];
    let nrm = cross3(col, row);
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for &k in &[0.0, (nz.max(1) - 1) as f32] {
        for &r in &[0.0, (ny.max(1) - 1) as f32] {
            for &c in &[0.0, (nx.max(1) - 1) as f32] {
                for axis in 0..3 {
                    let p = v.origin[axis]
                        + col[axis] * c * dx
                        + row[axis] * r * dy
                        + nrm[axis] * k * dz;
                    min[axis] = min[axis].min(p);
                    max[axis] = max[axis].max(p);
                }
            }
        }
    }
    (min, max)
}

/// Voxel size of `g` projected onto patient axis `axis`, taken from the grid
/// direction whose dominant component is that axis (exact for axis-aligned
/// grids, a reasonable proxy otherwise).
fn spacing_along_axis(g: &DecodedDose, axis: usize) -> Option<f32> {
    let (dz, dy, dx) = g.volume.spacing;
    let col = [g.iop[0], g.iop[1], g.iop[2]];
    let row = [g.iop[3], g.iop[4], g.iop[5]];
    let nrm = cross3(col, row);
    [(col, dx), (row, dy), (nrm, dz)]
        .into_iter()
        .filter(|(dir, _)| {
            let dominant = (0..3).fold(0, |best, i| {
                if dir[i].abs() > dir[best].abs() {
                    i
                } else {
                    best
                }
            });
            dominant == axis
        })
        .map(|(_, sp)| sp)
        .fold(None, |acc: Option<f32>, sp| {
            Some(acc.map_or(sp, |a| a.min(sp)))
        })
}

/// Trilinear sample of a dose grid at patient position `p` (mm); 0 outside.
fn sample_dose(g: &DecodedDose, p: [f32; 3]) -> f32 {
    let v = &g.volume;
    let (nz, ny, nx) = v.data.dim();
    let (dz, dy, dx) = v.spacing;
    let col = [g.iop[0], g.iop[1], g.iop[2]];
    let row = [g.iop[3], g.iop[4], g.iop[5]];
    let nrm = cross3(col, row);
    let off = [p[0] - v.origin[0], p[1] - v.origin[1], p[2] - v.origin[2]];
    let c = dot3(off, col) / dx;
    let r = dot3(off, row) / dy;
    let k = dot3(off, nrm) / dz;
    // Outside the voxel-centre hull (with half-voxel skirt) → no dose.
    if c < -0.5 || c > nx as f32 - 0.5 || r < -0.5 || r > ny as f32 - 0.5 {
        return 0.0;
    }
    if k < -0.5 || k > nz as f32 - 0.5 {
        return 0.0;
    }
    let (c0, r0, k0) = (c.floor(), r.floor(), k.floor());
    let (fc, fr, fk) = (c - c0, r - r0, k - k0);
    let sample = |ki: isize, ri: isize, ci: isize| -> f32 {
        let ki = ki.clamp(0, nz as isize - 1) as usize;
        let ri = ri.clamp(0, ny as isize - 1) as usize;
        let ci = ci.clamp(0, nx as isize - 1) as usize;
        v.data[[ki, ri, ci]]
    };
    let (ci, ri, ki) = (c0 as isize, r0 as isize, k0 as isize);
    let mut acc = 0.0;
    for (dzk, wz) in [(0_isize, 1.0 - fk), (1, fk)] {
        for (dyr, wy) in [(0_isize, 1.0 - fr), (1, fr)] {
            for (dxc, wx) in [(0_isize, 1.0 - fc), (1, fc)] {
                let w = wz * wy * wx;
                if w > 0.0 {
                    acc += w * sample(ki + dzk, ri + dyr, ci + dxc);
                }
            }
        }
    }
    acc
}

/// Sum arbitrary grids onto an axis-aligned union grid (finest spacing per
/// axis, capped at [`MAX_SUM_VOXELS`]).
fn resample_and_sum(grids: &[DecodedDose]) -> Result<DecodedDose, String> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut spacing = [f32::INFINITY; 3];
    for g in grids {
        let (gmin, gmax) = grid_bounds(g);
        for axis in 0..3 {
            min[axis] = min[axis].min(gmin[axis]);
            max[axis] = max[axis].max(gmax[axis]);
            if let Some(sp) = spacing_along_axis(g, axis) {
                spacing[axis] = spacing[axis].min(sp);
            }
        }
    }
    for axis in 0..3 {
        if !min[axis].is_finite() || !max[axis].is_finite() {
            return Err("dose grids have degenerate geometry".to_owned());
        }
        if !spacing[axis].is_finite() || spacing[axis] <= 0.0 {
            spacing[axis] = 1.0;
        }
    }

    let dims = |sp: [f32; 3]| -> [usize; 3] {
        let mut d = [0usize; 3];
        for axis in 0..3 {
            d[axis] = (((max[axis] - min[axis]) / sp[axis]).round() as usize) + 1;
        }
        d
    };
    let mut d = dims(spacing);
    let total = d[0] * d[1] * d[2];
    if total > MAX_SUM_VOXELS {
        let scale = (total as f64 / MAX_SUM_VOXELS as f64).cbrt() as f32;
        for sp in &mut spacing {
            *sp *= scale;
        }
        d = dims(spacing);
        warn!(
            "[dose_worker] union dose grid too large ({total} voxels); coarsened spacing by ×{scale:.2}"
        );
    }
    let [nx, ny, nz] = d;

    let mut data = Array3::<f32>::zeros([nz, ny, nx]);
    let mut max_gy = 0.0_f32;
    for zi in 0..nz {
        let pz = min[2] + zi as f32 * spacing[2];
        for yi in 0..ny {
            let py = min[1] + yi as f32 * spacing[1];
            for xi in 0..nx {
                let px = min[0] + xi as f32 * spacing[0];
                let mut val = 0.0;
                for g in grids {
                    val += sample_dose(g, [px, py, pz]);
                }
                data[[zi, yi, xi]] = val;
                if val > max_gy {
                    max_gy = val;
                }
            }
        }
    }

    let volume = ImageVolume {
        data,
        spacing: (spacing[2], spacing[1], spacing[0]),
        origin: min,
        iop: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        modality: Some("RTDOSE".to_owned()),
    };
    Ok(DecodedDose {
        volume: Arc::new(volume),
        iop: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        max_gy,
    })
}

// ── Dose stop defaults ────────────────────────────────────────────────────────

fn default_dose_stops(max_gy: f32) -> Vec<DoseColorStop> {
    [
        (0.10, Color32::from_rgb(0, 0, 139)),     // dark blue
        (0.28, Color32::from_rgb(0, 128, 0)),     // dark green
        (0.46, Color32::from_rgb(144, 238, 144)), // light green
        (0.64, Color32::from_rgb(255, 255, 0)),   // yellow
        (0.82, Color32::from_rgb(255, 140, 0)),   // orange
        (1.00, Color32::from_rgb(139, 0, 0)),     // dark red
    ]
    .iter()
    .map(|&(frac, color)| DoseColorStop {
        dose_gy: frac * max_gy,
        color,
    })
    .collect()
}

// ── Internal decoder ──────────────────────────────────────────────────────────

/// Decode an RT Dose DICOM object into a `DecodedDose` grid.
///
/// Returns `(decoded, dose_comment)`.
fn decode_dose(
    backend: &Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
) -> Result<(DecodedDose, String), String> {
    let obj = backend
        .get_instance_object(study_uid, series_uid, sop_uid, sop_class_uid)
        .map_err(|e| format!("Could not retrieve RT Dose: {e}"))?;

    // ── Geometry tags ─────────────────────────────────────────────────────────
    let rows = obj
        .element_opt(TAG_ROWS)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .ok_or("Missing Rows tag")? as usize;
    let cols = obj
        .element_opt(TAG_COLS)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .ok_or("Missing Columns tag")? as usize;
    let nframes = obj
        .element_opt(TAG_NUMBER_OF_FRAMES)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .unwrap_or(1) as usize;
    let bits = obj
        .element_opt(TAG_BITS_ALLOCATED)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u16>().ok())
        .unwrap_or(32);

    let iop: [f32; 6] = obj
        .element_opt(TAG_IMAGE_ORIENTATION)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some([
                v.first()?.trim().parse().ok()?,
                v.get(1)?.trim().parse().ok()?,
                v.get(2)?.trim().parse().ok()?,
                v.get(3)?.trim().parse().ok()?,
                v.get(4)?.trim().parse().ok()?,
                v.get(5)?.trim().parse().ok()?,
            ])
        })
        .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    let origin: [f32; 3] = obj
        .element_opt(TAG_IMAGE_POSITION)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let x = v.first()?.trim().parse().ok()?;
            let y = v.get(1)?.trim().parse().ok()?;
            let z = v.get(2)?.trim().parse().ok()?;
            Some([x, y, z])
        })
        .unwrap_or([0.0, 0.0, 0.0]);

    let (row_sp, col_sp) = obj
        .element_opt(TAG_PIXEL_SPACING)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let r = v.first()?.trim().parse::<f32>().ok()?;
            let c = v.get(1)?.trim().parse::<f32>().ok()?;
            Some((r, c))
        })
        .unwrap_or((1.0, 1.0));

    // GridFrameOffsetVector: per-frame offsets along the dose-grid normal (mm).
    let offsets: Vec<f32> = obj
        .element_opt(TAG_GRID_FRAME_OFFSET_VEC)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .map(|v| {
            v.iter()
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect()
        })
        .unwrap_or_default();

    // Slice spacing: difference between consecutive offsets (uniform grid assumed).
    let slice_sp = if offsets.len() >= 2 {
        (offsets[1] - offsets[0]).abs()
    } else {
        1.0
    };
    let spacing = (slice_sp, row_sp, col_sp);

    // DoseGridScaling: stored integer → Gy.
    let scaling = obj
        .element_opt(TAG_DOSE_GRID_SCALING)
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(1.0) as f32;

    let dose_comment = obj
        .element_opt(TAG_DOSE_COMMENT)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    // ── Pixel data ────────────────────────────────────────────────────────────
    let px_bytes = obj
        .element_opt(TAG_PIXEL_DATA)
        .ok()
        .flatten()
        .ok_or("Missing PixelData tag")?
        .to_bytes()
        .map_err(|e| format!("Could not read pixel data: {e}"))?
        .to_vec();

    let frame_len = rows * cols;
    if px_bytes.len() < nframes * frame_len * (bits as usize / 8) {
        return Err(format!(
            "Pixel data too short: got {} bytes, need {} ({}×{}×{}×{}B)",
            px_bytes.len(),
            nframes * frame_len * (bits as usize / 8),
            nframes,
            rows,
            cols,
            bits / 8,
        ));
    }

    let mut data = Array3::<f32>::zeros([nframes, rows, cols]);
    let mut max_dose: f32 = 0.0;

    match bits {
        32 => {
            for z in 0..nframes {
                for pixel_idx in 0..frame_len {
                    let byte_off = (z * frame_len + pixel_idx) * 4;
                    let raw = u32::from_le_bytes([
                        px_bytes[byte_off],
                        px_bytes[byte_off + 1],
                        px_bytes[byte_off + 2],
                        px_bytes[byte_off + 3],
                    ]);
                    let val = raw as f32 * scaling;
                    data[[z, pixel_idx / cols, pixel_idx % cols]] = val;
                    if val > max_dose {
                        max_dose = val;
                    }
                }
            }
        }
        16 => {
            for z in 0..nframes {
                for pixel_idx in 0..frame_len {
                    let byte_off = (z * frame_len + pixel_idx) * 2;
                    let raw = u16::from_le_bytes([px_bytes[byte_off], px_bytes[byte_off + 1]]);
                    let val = raw as f32 * scaling;
                    data[[z, pixel_idx / cols, pixel_idx % cols]] = val;
                    if val > max_dose {
                        max_dose = val;
                    }
                }
            }
        }
        _ => return Err(format!("Unsupported BitsAllocated for RT Dose: {bits}")),
    }

    let volume = ImageVolume {
        data,
        spacing,
        origin,
        iop: Some(iop),
        // RTDose volumes self-identify so the 3D pane uses the Otsu strategy
        // (HU thresholds make no sense for dose values).
        modality: Some("RTDOSE".to_owned()),
    };
    Ok((
        DecodedDose {
            volume: Arc::new(volume),
            iop,
            max_gy: max_dose,
        },
        dose_comment,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(
        origin: [f32; 3],
        spacing: (f32, f32, f32),
        dims: [usize; 3], // [nz, ny, nx]
        fill: f32,
    ) -> DecodedDose {
        let data = Array3::<f32>::from_elem(dims, fill);
        DecodedDose {
            volume: Arc::new(ImageVolume {
                data,
                spacing,
                origin,
                iop: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
                modality: Some("RTDOSE".to_owned()),
            }),
            iop: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            max_gy: fill,
        }
    }

    /// Identical grids take the fast path: direct voxel-wise addition.
    #[test]
    fn same_grid_sum_adds_voxelwise() {
        let a = grid([0.0; 3], (1.0, 1.0, 1.0), [2, 2, 2], 1.5);
        let b = grid([0.0; 3], (1.0, 1.0, 1.0), [2, 2, 2], 2.0);
        let sum = combine_doses(&[a, b]).expect("sum");
        assert_eq!(sum.volume.data.dim(), (2, 2, 2));
        assert!(sum.volume.data.iter().all(|&v| (v - 3.5).abs() < 1e-5));
        assert!((sum.max_gy - 3.5).abs() < 1e-5);
    }

    /// Disjoint tiles resample onto a union grid; each tile's values are
    /// preserved at its own location and the gap stays zero-free of cross-talk.
    #[test]
    fn disjoint_tiles_sum_preserves_values() {
        // Tile A: x ∈ [0, 1]; tile B: x ∈ [10, 11] (2×2×2 voxels, 1 mm).
        let a = grid([0.0, 0.0, 0.0], (1.0, 1.0, 1.0), [2, 2, 2], 2.0);
        let b = grid([10.0, 0.0, 0.0], (1.0, 1.0, 1.0), [2, 2, 2], 5.0);
        let sum = combine_doses(&[a, b]).expect("sum");
        let v = &sum.volume;
        // Union spans x 0..11 → 12 columns at 1 mm.
        assert_eq!(v.data.dim(), (2, 2, 12));
        assert!((v.data[[0, 0, 0]] - 2.0).abs() < 1e-4, "tile A preserved");
        assert!((v.data[[0, 0, 11]] - 5.0).abs() < 1e-4, "tile B preserved");
        assert!(v.data[[0, 0, 5]].abs() < 1e-4, "gap stays zero");
        assert!((sum.max_gy - 5.0).abs() < 1e-4);
    }

    /// Overlapping grids with different origins add in the overlap region.
    #[test]
    fn overlapping_grids_add_in_overlap() {
        let a = grid([0.0, 0.0, 0.0], (1.0, 1.0, 1.0), [2, 2, 4], 1.0);
        let b = grid([2.0, 0.0, 0.0], (1.0, 1.0, 1.0), [2, 2, 4], 1.0);
        let sum = combine_doses(&[a, b]).expect("sum");
        let v = &sum.volume;
        assert_eq!(v.data.dim(), (2, 2, 6));
        assert!((v.data[[0, 0, 0]] - 1.0).abs() < 1e-4, "A only");
        assert!((v.data[[0, 0, 3]] - 2.0).abs() < 1e-4, "overlap adds");
        assert!((v.data[[0, 0, 5]] - 1.0).abs() < 1e-4, "B only");
    }

    /// Different resolutions: the union grid uses the finest spacing per axis.
    #[test]
    fn union_grid_uses_finest_spacing() {
        let a = grid([0.0, 0.0, 0.0], (2.0, 2.0, 2.0), [2, 2, 2], 1.0);
        let b = grid([10.0, 0.0, 0.0], (1.0, 1.0, 0.5), [2, 2, 2], 1.0);
        let sum = combine_doses(&[a, b]).expect("sum");
        // x spans 0..10.5 at 0.5 mm → 22 columns.
        assert_eq!(sum.volume.data.dim().2, 22);
        assert!((sum.volume.spacing.2 - 0.5).abs() < 1e-5);
    }
}
