mod parametric_map;

#[cfg(test)]
pub(in crate::app) use parametric_map::tests as pm_tests;
pub(in crate::app) use parametric_map::{
    DosePmRole, PmGeometry, SOP_PARAMETRIC_MAP, decode_dose_pm_object, dose_pm_role, pm_geometry,
    pm_volume_origin, rwvm,
};

use crate::app::types::TabId;
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use dicom_core::Tag;
use log::{info, warn};
use ndarray::{Array3, Axis, Zip};

use crate::backend::{DicomBackend, RetrieveRef};
use crate::model::matrix4::{Mat4, invert_4x4, is_identity, transform_point};
use crate::model::{
    Colormap, DecodedDose, DoseFrame, DosePlacement, ImageVolume, OverlayLayer, RtDoseInfo,
    default_dose_stops,
};

use super::object_download::{DownloadReport, retrieve_reporting};
use super::types::TaskResult;

// ── DICOM tags ────────────────────────────────────────────────────────────────
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_REPRESENTATION: Tag = Tag(0x0028, 0x0103);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_DOSE_GRID_SCALING: Tag = Tag(0x3004, 0x000E);
const TAG_GRID_FRAME_OFFSET_VEC: Tag = Tag(0x3004, 0x000C);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_DOSE_COMMENT: Tag = Tag(0x3004, 0x0006);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);

// ── Public entry points ───────────────────────────────────────────────────────

/// Load an RT Dose instance and send its pixel grid as a `DoseOverlayReady`
/// result for the given MPR viewer tab.
///
/// Runs entirely on the calling thread; meant to be spawned with
/// `std::thread::spawn` in parallel with the RTSTRUCT loading thread.
///
/// With a `placement`, a dose in another frame of reference is resampled into
/// the canvas's through its registration, and one no registration reaches is
/// not shown (a warning says so) — never drawn in the wrong frame.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_dose_overlay(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    placement: Option<&DosePlacement>,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let decoded = decode_dose(
        &backend,
        &study_uid,
        &series_uid,
        &sop_uid,
        &sop_class_uid,
        &mut FirstImageGate::open(),
        &DownloadReport {
            tab_id,
            tx: &tx,
            ctx: &ctx,
        },
    )
    .map_err(DoseLoadError::Failed)
    .and_then(|d| {
        let placed = place_dose(d.dose, &d.frame_of_reference_uid, placement)?;
        Ok((placed, d.comment))
    });
    match decoded {
        Ok((decoded, dose_comment)) => {
            let label = if dose_comment.is_empty() {
                "RT Dose".to_owned()
            } else {
                dose_comment.clone()
            };
            let overlay = Box::new(dose_overlay_layer(&decoded, label));
            let _ = tx.send(TaskResult::DoseOverlayReady {
                tab_id,
                overlay,
                dose_comment,
            });
        }
        Err(DoseLoadError::Unregistered(for_uid)) => {
            let _ = tx.send(TaskResult::SeriesViewerWarning {
                tab_id,
                message: format!(
                    "A dose is not shown: its frame of reference is not registered to the \
                     image.\nDose {sop_uid}, frame of reference {for_uid}"
                ),
            });
        }
        Err(DoseLoadError::Failed(e)) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_id,
                error: format!("RT Dose load failed: {e}"),
            });
        }
    }
    ctx.request_repaint();
}

/// Why a dose could not be shown.
#[derive(Debug)]
pub(super) enum DoseLoadError {
    /// Retrieval or decoding failed.
    Failed(String),
    /// The dose is in this frame of reference, which no registration relates
    /// to the canvas's.
    Unregistered(String),
}

impl From<String> for DoseLoadError {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

/// Put a decoded dose into the canvas frame `placement` describes: as it is
/// when it is already there (or either frame is unknown), resampled through
/// the registration when it is in a registered frame.
pub(super) fn place_dose(
    dose: DecodedDose,
    for_uid: &str,
    placement: Option<&DosePlacement>,
) -> Result<DecodedDose, DoseLoadError> {
    let Some(placement) = placement else {
        return Ok(dose);
    };
    match placement.frame_of(for_uid) {
        DoseFrame::Canvas => Ok(dose),
        DoseFrame::Registered(m) => Ok(resample_rigid(&dose, &m)?),
        DoseFrame::Unregistered => Err(DoseLoadError::Unregistered(for_uid.to_owned())),
    }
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
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    match decode_dose(
        &backend,
        &study_uid,
        &series_uid,
        &sop_uid,
        &sop_class_uid,
        &mut FirstImageGate::open(),
        &DownloadReport {
            tab_id,
            tx: &tx,
            ctx: &ctx,
        },
    ) {
        Ok(DecodedObject {
            dose: decoded,
            comment: dose_comment,
            ..
        }) => {
            send_dose_as_primary(&tx, tab_id, &decoded);
            if !dose_comment.is_empty() {
                let _ = tx.send(TaskResult::RtTabLabel {
                    tab_id,
                    label: dose_comment,
                });
            }
        }
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_id,
                error: format!("RT Dose load failed: {e}"),
            });
        }
    }
    ctx.request_repaint();
}

/// Deliver a decoded dose grid as the primary MPR volume via the standard
/// message sequence. Per the worker invariant, `SeriesViewerDone` must NOT be
/// sent for in-memory volumes.
fn send_dose_as_primary(tx: &mpsc::Sender<TaskResult>, tab_id: TabId, decoded: &DecodedDose) {
    let _ = tx.send(TaskResult::SeriesViewerSpacing {
        tab_id,
        spacing_mm: decoded.volume.spacing,
    });
    let _ = tx.send(TaskResult::SeriesViewerIop {
        tab_id,
        iop: decoded.iop,
    });
    let wc = (decoded.max_gy / 2.0) as f64;
    let ww = decoded.max_gy.max(1.0) as f64;
    let _ = tx.send(TaskResult::SeriesViewerWl { tab_id, wc, ww });
    // `ImageVolume` is deliberately not `Clone`; rebuild it from parts (the
    // voxel array clone is the unavoidable cost of handing over ownership).
    let v = decoded.volume.as_ref();
    let _ = tx.send(TaskResult::MprVolumeReady {
        tab_id,
        volume: ImageVolume {
            data: v.data.clone(),
            spacing: v.spacing,
            origin: v.origin,
            iop: v.iop,
            modality: v.modality.clone(),
            slice_source: v.slice_source.clone(),
            mr: v.mr,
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
///
/// `gate` holds the pixel conversion back until the tab's first image is up;
/// pass [`FirstImageGate::open`] when there is nothing to wait for.
///
/// `placement` (a dose-baseline tab, plan-73) puts each dose into the canvas
/// frame — see [`place_dose`]; the cached grids are already placed. A dose in
/// an unregistered frame is skipped like one that failed to load.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_dose_selection(
    backend: Arc<dyn DicomBackend>,
    selection: Vec<(usize, RtDoseInfo)>,
    cached: HashMap<String, DecodedDose>,
    as_primary: bool,
    placement: Option<Arc<DosePlacement>>,
    mut gate: FirstImageGate,
    tab_id: TabId,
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
                        tab_id,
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
                &mut gate,
                &DownloadReport {
                    tab_id,
                    tx: &tx,
                    ctx: &ctx,
                },
            )
            .map_err(DoseLoadError::Failed)
            .and_then(|d| place_dose(d.dose, &d.frame_of_reference_uid, placement.as_deref()))
            {
                Ok(decoded) => {
                    newly_decoded.push((info.sop_uid.clone(), decoded.clone()));
                    decoded
                }
                Err(e) => {
                    warn!(
                        "[dose_worker] skipping dose {} in selection: {e:?}",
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
            tab_id,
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
                    tab_id,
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
        send_dose_as_primary(&tx, tab_id, &combined);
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
        tab_id,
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
            slice_source: None,
            mr: None,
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

/// Unit vector along `v`; `v` unchanged when it is (near) zero.
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt();
    if len > 1e-6 { v.map(|c| c / len) } else { v }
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
        slice_source: None,
        mr: None,
    };
    Ok(DecodedDose {
        volume: Arc::new(volume),
        iop: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        max_gy,
    })
}

/// `g` moved by the rigid transform `m` (its frame → the canvas frame) and
/// resampled trilinearly onto an axis-aligned grid over the moved extent. Each
/// axis takes the spacing of the grid direction it lines up with best (capped
/// at [`MAX_SUM_VOXELS`], like a sum). The identity returns the grid as is.
pub(super) fn resample_rigid(g: &DecodedDose, m: &Mat4) -> Result<DecodedDose, String> {
    if is_identity(m) {
        return Ok(g.clone());
    }
    let inv = invert_4x4(m).ok_or("singular registration matrix")?;
    let v = &g.volume;
    let (nz, ny, nx) = v.data.dim();
    let (dz, dy, dx) = v.spacing;
    let col = [g.iop[0], g.iop[1], g.iop[2]];
    let row = [g.iop[3], g.iop[4], g.iop[5]];
    let nrm = normalize3(cross3(col, row));

    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for &k in &[0.0, (nz.max(1) - 1) as f32] {
        for &r in &[0.0, (ny.max(1) - 1) as f32] {
            for &c in &[0.0, (nx.max(1) - 1) as f32] {
                let p: [f32; 3] = std::array::from_fn(|a| {
                    v.origin[a] + col[a] * c * dx + row[a] * r * dy + nrm[a] * k * dz
                });
                let q = transform_point(m, p);
                for a in 0..3 {
                    min[a] = min[a].min(q[a]);
                    max[a] = max[a].max(q[a]);
                }
            }
        }
    }
    if min.iter().chain(&max).any(|x| !x.is_finite()) {
        return Err("dose grid has degenerate geometry".to_owned());
    }
    // The rotated grid directions, and the spacing each target axis takes.
    let rot = |d: [f32; 3]| -> [f32; 3] {
        std::array::from_fn(|i| m[i][0] * d[0] + m[i][1] * d[1] + m[i][2] * d[2])
    };
    let dirs = [(rot(col), dx), (rot(row), dy), (rot(nrm), dz)];
    let mut spacing: [f32; 3] = std::array::from_fn(|a| {
        dirs.iter()
            .max_by(|x, y| x.0[a].abs().total_cmp(&y.0[a].abs()))
            .map_or(1.0, |d| d.1)
    });
    for sp in &mut spacing {
        if !sp.is_finite() || *sp <= 0.0 {
            *sp = 1.0;
        }
    }
    let dims = |sp: [f32; 3]| -> [usize; 3] {
        std::array::from_fn(|a| ((max[a] - min[a]) / sp[a]).round() as usize + 1)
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
            "[dose_worker] registered dose grid too large ({total} voxels); coarsened ×{scale:.2}"
        );
    }
    let [tx, ty, tz] = d;
    let mut data = Array3::<f32>::zeros([tz, ty, tx]);
    let mut max_gy = 0.0_f32;
    for zi in 0..tz {
        for yi in 0..ty {
            for xi in 0..tx {
                let p = [
                    min[0] + xi as f32 * spacing[0],
                    min[1] + yi as f32 * spacing[1],
                    min[2] + zi as f32 * spacing[2],
                ];
                let val = sample_dose(g, transform_point(&inv, p));
                data[[zi, yi, xi]] = val;
                max_gy = max_gy.max(val);
            }
        }
    }
    let identity_iop = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    Ok(DecodedDose {
        volume: Arc::new(ImageVolume {
            data,
            spacing: (spacing[2], spacing[1], spacing[0]),
            origin: min,
            iop: Some(identity_iop),
            modality: Some("RTDOSE".to_owned()),
            slice_source: None,
            mr: None,
        }),
        iop: identity_iop,
        max_gy,
    })
}

// ── Internal decoder ──────────────────────────────────────────────────────────

/// Holds an RT Dose's pixel conversion back until its tab's first image is up.
///
/// Only the conversion waits, not the retrieval: over a network the retrieval
/// is the slow part and belongs alongside the image load. The conversion is
/// ~100 ms of CPU for a plan dose, and run alongside the RTSTRUCT parse and the
/// volume build it measurably delayed the first image.
pub(super) struct FirstImageGate(Option<mpsc::Receiver<()>>);

/// Longest a dose waits for its tab's first image. A safety net only: the tab
/// fires the signal when its volume lands and drops it on an error or when it
/// closes, and either releases the wait at once.
const FIRST_IMAGE_WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(10);

impl FirstImageGate {
    /// A gate that holds nothing back — the image is up already, or the dose is
    /// the image.
    pub(super) fn open() -> Self {
        Self(None)
    }

    /// A closed gate and the signal that releases it: send on it, or drop it.
    pub(super) fn closed() -> (Self, mpsc::Sender<()>) {
        let (signal, rx) = mpsc::channel();
        (Self(Some(rx)), signal)
    }

    /// Block until released (at most [`FIRST_IMAGE_WAIT_MAX`]) and return how
    /// long that took. Only the first call waits.
    fn wait(&mut self) -> std::time::Duration {
        let Some(rx) = self.0.take() else {
            return std::time::Duration::ZERO;
        };
        let started = std::time::Instant::now();
        if let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(FIRST_IMAGE_WAIT_MAX) {
            warn!(
                "[dose_worker] first image not up after {} s, converting the dose anyway",
                FIRST_IMAGE_WAIT_MAX.as_secs()
            );
        }
        started.elapsed()
    }
}

/// A decoded dose and what the loaders need to know about it.
pub(super) struct DecodedObject {
    pub dose: DecodedDose,
    /// Dose Comment (RT Dose) or Content Label (Parametric Map).
    pub comment: String,
    /// Frame of Reference UID (0020,0052); empty when absent.
    pub frame_of_reference_uid: String,
}

/// Decode an RT Dose or a dose Parametric Map into a `DecodedDose` grid.
///
/// The object is retrieved at once; the pixel conversion then waits on `gate`
/// (see [`FirstImageGate`]).
fn decode_dose(
    backend: &Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
    gate: &mut FirstImageGate,
    report: &DownloadReport,
) -> Result<DecodedObject, String> {
    let t_start = std::time::Instant::now();
    // Shown on the tab while it arrives: a dose can take minutes after the
    // last image over a slow link.
    let obj = retrieve_reporting(
        &**backend,
        &RetrieveRef::new(study_uid, series_uid, sop_uid, sop_class_uid),
        "RT Dose",
        report,
    )
    .map_err(|e| format!("Could not retrieve RT Dose: {e}"))?;
    let retrieve_ms = t_start.elapsed().as_secs_f64() * 1000.0;

    let held = gate.wait();
    if !held.is_zero() {
        info!(
            "[load-timing] RTDOSE {sop_uid}: conversion held {:.0} ms for the first image",
            held.as_secs_f64() * 1000.0
        );
    }
    let t_pixels = std::time::Instant::now();
    let (dose, comment) = if sop_class_uid == SOP_PARAMETRIC_MAP {
        decode_dose_pm_object(&obj)?
    } else {
        decode_dose_object(&obj)?
    };
    let (nframes, rows, cols) = dose.volume.data.dim();
    info!(
        "[load-timing] RTDOSE {sop_uid}: retrieve+object parse {retrieve_ms:.0} ms, \
         conversion {:.0} ms ({nframes}×{rows}×{cols})",
        t_pixels.elapsed().as_secs_f64() * 1000.0
    );
    let frame_of_reference_uid = obj
        .element_opt(TAG_FRAME_OF_REFERENCE_UID)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    Ok(DecodedObject {
        dose,
        comment,
        frame_of_reference_uid,
    })
}

/// Decode a retrieved RT Dose object into a `DecodedDose` grid. Returns
/// `(decoded, dose_comment)`.
pub(super) fn decode_dose_object(
    obj: &dicom_object::DefaultDicomObject,
) -> Result<(DecodedDose, String), String> {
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
    let lattice = frame_lattice(&offsets, nframes);
    let spacing = (lattice.step, row_sp, col_sp);

    // The volume starts at the lowest plane along the normal, which is frame
    // 0's IPP only when the offsets ascend.
    let normal = normalize3(cross3([iop[0], iop[1], iop[2]], [iop[3], iop[4], iop[5]]));
    let origin: [f32; 3] = std::array::from_fn(|i| origin[i] + lattice.first * normal[i]);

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
    // Borrowed when the value is held as bytes, as it normally is; this used to
    // copy the whole pixel payload (~100 MB for a plan dose) unconditionally.
    let signed = obj
        .element_opt(TAG_PIXEL_REPRESENTATION)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u16>().ok())
        == Some(1);
    let pixel_data = obj
        .element_opt(TAG_PIXEL_DATA)
        .ok()
        .flatten()
        .ok_or("Missing PixelData tag")?;
    // Native (uncompressed) pixel data is read in place: dicom-rs already holds
    // it in native byte order, whatever the transfer syntax. Only encapsulated
    // (compressed) data goes through the decoder.
    let (data, max_dose) = if pixel_data.value().fragments().is_some() {
        use dicom_pixeldata::PixelDecoder as _;
        let decoded = obj
            .decode_pixel_data()
            .map_err(|e| format!("Could not decode pixel data: {e}"))?;
        dose_grid_from_pixels(decoded.data(), [nframes, rows, cols], bits, signed, scaling)?
    } else {
        let px_bytes = pixel_data
            .to_bytes()
            .map_err(|e| format!("Could not read pixel data: {e}"))?;
        dose_grid_from_pixels(&px_bytes, [nframes, rows, cols], bits, signed, scaling)?
    };
    let data = lattice.resample(data);

    let volume = ImageVolume {
        data,
        spacing,
        origin,
        iop: Some(iop),
        // RTDose volumes self-identify so the 3D pane uses the Otsu strategy
        // (HU thresholds make no sense for dose values).
        modality: Some("RTDOSE".to_owned()),
        slice_source: None,
        mr: None,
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

/// Where the frames of an RT Dose lie along the grid normal, and how to turn
/// them into the evenly spaced, ascending stack an `ImageVolume` needs.
///
/// GridFrameOffsetVector (3004,000C) may descend (frame 0 is then the
/// *highest* plane) and need not be evenly spaced. Stacking the frames in
/// stored order `|offset1 - offset0|` apart mirrors a descending grid about
/// frame 0, and puts every frame after an uneven step at the wrong height.
#[derive(Debug, PartialEq)]
struct FrameLattice {
    /// Position of output slice 0 relative to frame 0 along the normal (mm).
    first: f32,
    /// Output slice spacing (mm), always positive.
    step: f32,
    /// Per output slice: the two source frames bracketing it and the weight of
    /// the second. `None` when the output is the stored stack unchanged.
    slices: Option<Vec<(usize, usize, f32)>>,
}

/// Relative tolerance on the frame steps for a grid to count as even.
const FRAME_STEP_TOL: f32 = 1e-3;
/// Cap on the resampled slice count, as a multiple of the frame count, so a
/// single tiny step cannot blow the grid up.
const MAX_RESAMPLE_FACTOR: usize = 4;

/// Work out the frame lattice from GridFrameOffsetVector. Offsets are taken
/// relative to the first entry, which covers both the relative form (starting
/// at 0) and the absolute one (starting at the IPP's position).
fn frame_lattice(offsets: &[f32], nframes: usize) -> FrameLattice {
    let unchanged = |step: f32| FrameLattice {
        first: 0.0,
        step,
        slices: None,
    };
    if nframes < 2 {
        return unchanged(1.0);
    }
    if offsets.len() != nframes || offsets.iter().any(|o| !o.is_finite()) {
        warn!(
            "[dose_worker] GridFrameOffsetVector has {} usable values for {nframes} frames; \
             assuming evenly spaced ascending frames",
            offsets.len()
        );
        let step = match offsets {
            [a, b, ..] if (b - a).abs() > 1e-4 => (b - a).abs(),
            _ => 1.0,
        };
        return unchanged(step);
    }

    let rel: Vec<f32> = offsets.iter().map(|o| o - offsets[0]).collect();
    let mut order: Vec<usize> = (0..nframes).collect();
    order.sort_by(|&a, &b| rel[a].total_cmp(&rel[b]));
    let pos: Vec<f32> = order.iter().map(|&i| rel[i]).collect();
    let (lo, hi) = (pos[0], pos[nframes - 1]);
    let (min_step, max_step) = pos
        .windows(2)
        .map(|w| w[1] - w[0])
        .fold((f32::INFINITY, 0.0_f32), |(a, b), d| (a.min(d), b.max(d)));
    if min_step <= 1e-4 {
        warn!("[dose_worker] GridFrameOffsetVector repeats a plane; stacking frames as stored");
        return unchanged(((hi - lo) / (nframes - 1) as f32).max(1.0));
    }

    let mean_step = (hi - lo) / (nframes - 1) as f32;
    if max_step - min_step <= FRAME_STEP_TOL * mean_step {
        if order.iter().enumerate().all(|(s, &i)| s == i) {
            return unchanged(mean_step);
        }
        return FrameLattice {
            first: lo,
            step: mean_step,
            slices: Some(order.iter().map(|&i| (i, i, 0.0)).collect()),
        };
    }

    // Uneven: resample onto the finest step, linearly between the two frames
    // bracketing each output plane.
    let n_out = (((hi - lo) / min_step).round() as usize + 1).min(MAX_RESAMPLE_FACTOR * nframes);
    let step = (hi - lo) / (n_out - 1) as f32;
    warn!(
        "[dose_worker] GridFrameOffsetVector is unevenly spaced (steps {min_step:.3} to \
         {max_step:.3} mm); resampling {nframes} frames onto {n_out} planes {step:.3} mm apart"
    );
    let mut k = 0;
    let slices = (0..n_out)
        .map(|s| {
            let z = lo + s as f32 * step;
            while k + 2 < nframes && pos[k + 1] < z {
                k += 1;
            }
            let t = ((z - pos[k]) / (pos[k + 1] - pos[k])).clamp(0.0, 1.0);
            (order[k], order[k + 1], t)
        })
        .collect();
    FrameLattice {
        first: lo,
        step,
        slices: Some(slices),
    }
}

impl FrameLattice {
    /// Rearrange the stored `[frames, rows, columns]` grid onto this lattice.
    fn resample(&self, data: Array3<f32>) -> Array3<f32> {
        let Some(slices) = &self.slices else {
            return data;
        };
        let (_, rows, cols) = data.dim();
        let mut out = Array3::<f32>::zeros([slices.len(), rows, cols]);
        for (s, &(a, b, t)) in slices.iter().enumerate() {
            Zip::from(out.index_axis_mut(Axis(0), s))
                .and(data.index_axis(Axis(0), a))
                .and(data.index_axis(Axis(0), b))
                .for_each(|o, &va, &vb| *o = va + (vb - va) * t);
        }
        out
    }
}

/// Convert RT Dose pixel data into a `[frames, rows, columns]` grid in Gy, and
/// the grid's maximum (never below 0).
///
/// Samples are read in native byte order (how dicom-rs holds native pixel
/// data and how its decoder returns encapsulated data), as two's complement
/// when `signed` (PixelRepresentation 1, allowed for DoseType ERROR), and
/// scaled by DoseGridScaling (3004,000E). The grid is laid out in exactly the
/// order the samples are stored, so it is built in one pass over the byte
/// chunks rather than by indexing each voxel: a plan dose has tens of
/// millions of them.
fn dose_grid_from_pixels(
    px_bytes: &[u8],
    [nframes, rows, cols]: [usize; 3],
    bits: u16,
    signed: bool,
    scaling: f32,
) -> Result<(Array3<f32>, f32), String> {
    let need = nframes * rows * cols * (bits as usize / 8);
    if px_bytes.len() < need {
        return Err(format!(
            "Pixel data too short: got {} bytes, need {need} ({nframes}×{rows}×{cols}×{}B)",
            px_bytes.len(),
            bits / 8,
        ));
    }
    let bytes = &px_bytes[..need];
    let values: Vec<f32> = match (bits, signed) {
        (32, false) => bytes
            .chunks_exact(4)
            .map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as f32 * scaling)
            .collect(),
        (32, true) => bytes
            .chunks_exact(4)
            .map(|b| i32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as f32 * scaling)
            .collect(),
        (16, false) => bytes
            .chunks_exact(2)
            .map(|b| u16::from_ne_bytes([b[0], b[1]]) as f32 * scaling)
            .collect(),
        (16, true) => bytes
            .chunks_exact(2)
            .map(|b| i16::from_ne_bytes([b[0], b[1]]) as f32 * scaling)
            .collect(),
        _ => return Err(format!("Unsupported BitsAllocated for RT Dose: {bits}")),
    };
    let max = values
        .iter()
        .fold(0.0f32, |max, &v| if v > max { v } else { max });
    let grid = Array3::from_shape_vec([nframes, rows, cols], values)
        .map_err(|e| format!("RT Dose grid shape: {e}"))?;
    Ok((grid, max))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_gate_does_not_wait() {
        assert!(FirstImageGate::open().wait().is_zero());
    }

    /// The tab fires the signal when its volume lands, and drops it on an error
    /// or when it closes — both must let the dose go ahead.
    #[test]
    fn a_gate_is_released_by_its_signal_or_by_dropping_it() {
        let (mut signalled, signal) = FirstImageGate::closed();
        signal.send(()).unwrap();
        assert!(signalled.wait() < std::time::Duration::from_secs(1));

        let (mut dropped, signal) = FirstImageGate::closed();
        drop(signal);
        assert!(dropped.wait() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn a_gate_waits_for_a_later_signal_and_only_once() {
        let (mut gate, signal) = FirstImageGate::closed();
        let tab = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            let _ = signal.send(());
        });
        assert!(gate.wait() >= std::time::Duration::from_millis(20));
        assert!(gate.wait().is_zero(), "a second wait returns at once");
        tab.join().unwrap();
    }

    /// The per-voxel conversion `dose_grid_from_pixels` replaced, kept as the
    /// reference it must agree with.
    fn per_voxel_grid(
        px: &[u8],
        [nz, ny, nx]: [usize; 3],
        bits: u16,
        scaling: f32,
    ) -> (Array3<f32>, f32) {
        let mut data = Array3::<f32>::zeros([nz, ny, nx]);
        let mut max = 0.0f32;
        let frame_len = ny * nx;
        let step = bits as usize / 8;
        for z in 0..nz {
            for p in 0..frame_len {
                let off = (z * frame_len + p) * step;
                let raw = match step {
                    4 => {
                        u32::from_le_bytes([px[off], px[off + 1], px[off + 2], px[off + 3]]) as f32
                    }
                    _ => u16::from_le_bytes([px[off], px[off + 1]]) as f32,
                };
                let v = raw * scaling;
                data[[z, p / nx, p % nx]] = v;
                if v > max {
                    max = v;
                }
            }
        }
        (data, max)
    }

    #[test]
    fn pixel_conversion_matches_the_per_voxel_reference() {
        let dims = [3, 4, 5];
        for bits in [16u16, 32] {
            let len = dims.iter().product::<usize>() * bits as usize / 8;
            let px: Vec<u8> = (0..len).map(|i| (i * 37 % 251) as u8).collect();
            let (got, got_max) = dose_grid_from_pixels(&px, dims, bits, false, 0.001).unwrap();
            let (want, want_max) = per_voxel_grid(&px, dims, bits, 0.001);
            assert_eq!(got, want, "{bits}-bit grid");
            assert_eq!(got_max, want_max, "{bits}-bit max");
        }
    }

    #[test]
    fn pixel_conversion_lays_out_frames_rows_columns() {
        // 2 frames × 1 row × 2 columns, 16-bit samples 1, 2, 3, 4.
        let px = [1u8, 0, 2, 0, 3, 0, 4, 0];
        let (grid, max) = dose_grid_from_pixels(&px, [2, 1, 2], 16, false, 0.5).unwrap();
        assert_eq!(grid[[0, 0, 1]], 1.0);
        assert_eq!(grid[[1, 0, 0]], 1.5);
        assert_eq!(max, 2.0);
    }

    #[test]
    fn pixel_conversion_reads_signed_samples() {
        let px: Vec<u8> = [-2_i16, 3].iter().flat_map(|v| v.to_ne_bytes()).collect();
        let (grid, max) = dose_grid_from_pixels(&px, [1, 1, 2], 16, true, 0.5).unwrap();
        assert_eq!(grid[[0, 0, 0]], -1.0);
        assert_eq!(max, 1.5);
        let px: Vec<u8> = [-4_i32, 1].iter().flat_map(|v| v.to_ne_bytes()).collect();
        let (grid, _) = dose_grid_from_pixels(&px, [1, 1, 2], 32, true, 0.5).unwrap();
        assert_eq!(grid[[0, 0, 0]], -2.0);
    }

    /// Ascending, evenly spaced frames are used as stored.
    #[test]
    fn ascending_offsets_keep_the_stored_stack() {
        let l = frame_lattice(&[0.0, 2.5, 5.0, 7.5], 4);
        assert_eq!(l.first, 0.0);
        assert!((l.step - 2.5).abs() < 1e-6);
        assert_eq!(l.slices, None);
        // Absolute form (starting at the IPP's position) is the same grid.
        assert_eq!(frame_lattice(&[-40.0, -37.5, -35.0, -32.5], 4), l);
    }

    /// A descending vector is reversed into an ascending stack that starts
    /// at the lowest plane, not mirrored about frame 0.
    #[test]
    fn descending_offsets_are_reversed() {
        let l = frame_lattice(&[0.0, -0.5, -1.0], 3);
        assert!((l.first - -1.0).abs() < 1e-6);
        assert!((l.step - 0.5).abs() < 1e-6);
        let data = Array3::from_shape_vec([3, 1, 1], vec![10.0, 20.0, 30.0]).unwrap();
        let out = l.resample(data);
        assert_eq!(
            out.iter().copied().collect::<Vec<_>>(),
            vec![30.0, 20.0, 10.0]
        );
    }

    /// Uneven frames are resampled onto the finest step, linearly between
    /// the frames bracketing each plane.
    #[test]
    fn uneven_offsets_are_resampled() {
        let l = frame_lattice(&[0.0, 1.0, 3.0], 3);
        assert_eq!(l.first, 0.0);
        assert!((l.step - 1.0).abs() < 1e-6);
        let data = Array3::from_shape_vec([3, 1, 1], vec![0.0, 1.0, 5.0]).unwrap();
        let out = l.resample(data);
        assert_eq!(
            out.iter().copied().collect::<Vec<_>>(),
            vec![0.0, 1.0, 3.0, 5.0]
        );
    }

    /// A missing or short vector degrades to evenly spaced stored frames.
    #[test]
    fn unusable_offsets_fall_back_to_the_stored_stack() {
        assert_eq!(frame_lattice(&[], 3).slices, None);
        assert_eq!(frame_lattice(&[], 3).step, 1.0);
        assert_eq!(frame_lattice(&[0.0, -2.0], 3).step, 2.0);
        assert_eq!(frame_lattice(&[0.0, 0.0, 0.0], 3).slices, None);
    }

    #[test]
    fn pixel_conversion_ignores_padding_and_rejects_bad_input() {
        // Two 16-bit samples plus one byte of padding.
        let px = [1u8, 0, 2, 0, 0xFF];
        let (grid, _) = dose_grid_from_pixels(&px, [1, 1, 2], 16, false, 1.0).unwrap();
        assert_eq!(grid[[0, 0, 1]], 2.0);
        let short = dose_grid_from_pixels(&px[..3], [1, 1, 2], 16, false, 1.0).unwrap_err();
        assert!(short.contains("too short"), "{short}");
        let bits = dose_grid_from_pixels(&px, [1, 1, 1], 8, false, 1.0).unwrap_err();
        assert!(bits.contains("Unsupported"), "{bits}");
    }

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
                slice_source: None,
                mr: None,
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

    /// A pure translation moves the dose maximum by exactly that offset.
    #[test]
    fn rigid_resample_moves_the_maximum_by_the_translation() {
        let mut g = grid([0.0; 3], (1.0, 1.0, 1.0), [5, 5, 5], 0.0);
        Arc::get_mut(&mut g.volume).unwrap().data[[2, 1, 3]] = 7.0;
        g.max_gy = 7.0;
        let mut m = crate::model::matrix4::identity4();
        m[0][3] = 10.0;
        m[1][3] = -4.0;
        m[2][3] = 2.0;
        let moved = resample_rigid(&g, &m).unwrap();
        let v = &moved.volume;
        let (z, y, x) = v
            .data
            .indexed_iter()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .unwrap();
        let at = [
            v.origin[0] + x as f32 * v.spacing.2,
            v.origin[1] + y as f32 * v.spacing.1,
            v.origin[2] + z as f32 * v.spacing.0,
        ];
        assert_eq!(at, [3.0 + 10.0, 1.0 - 4.0, 2.0 + 2.0]);
        assert!((moved.max_gy - 7.0).abs() < 1e-5);
        // The identity hands the grid back untouched.
        let same = resample_rigid(&g, &crate::model::matrix4::identity4()).unwrap();
        assert_eq!(same.volume.origin, g.volume.origin);
    }

    /// Placement: same frame as is, registered frame moved, unregistered refused.
    #[test]
    fn placement_moves_registered_doses_and_refuses_unregistered_ones() {
        let mut m = crate::model::matrix4::identity4();
        m[0][3] = 5.0;
        let placement = DosePlacement {
            canvas_for: "CT".to_owned(),
            to_canvas: [("MR".to_owned(), m)].into_iter().collect(),
        };
        let g = || grid([0.0; 3], (1.0, 1.0, 1.0), [2, 2, 2], 1.0);
        let same = place_dose(g(), "CT", Some(&placement)).unwrap();
        assert_eq!(same.volume.origin, [0.0; 3]);
        let moved = place_dose(g(), "MR", Some(&placement)).unwrap();
        assert_eq!(moved.volume.origin, [5.0, 0.0, 0.0]);
        assert!(matches!(
            place_dose(g(), "PET", Some(&placement)),
            Err(DoseLoadError::Unregistered(f)) if f == "PET"
        ));
        // Unknown frames are shown as they are, as before frames were checked.
        assert!(place_dose(g(), "", Some(&placement)).is_ok());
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
