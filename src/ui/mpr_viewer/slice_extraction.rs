// ---------------------------------------------------------------------------
// Slice extraction and registration overlay compositing.
//
// All functions here are pure computation — no egui UI, no structure concerns.
// ---------------------------------------------------------------------------

use std::sync::Arc;

use egui::Rect;
use rayon::prelude::*;

use crate::model::overlay::Colormap;
use crate::model::{Cursor3D, DoseColorStop, ImageVolume, windowing::hu_slice_to_color_image};

use super::geometry::{cross3, dot3};
use super::types::Plane;

// ── Dose overlay parameters ───────────────────────────────────────────────────

/// Parameters for per-pixel dose-wash compositing.
/// Built from an `OverlayLayer` each render frame; all fields must be `Send`.
pub(super) struct DoseOverlayParams {
    pub(super) volume: Arc<ImageVolume>,
    pub(super) iop: [f32; 6],
    pub(super) alpha: f32,
    pub(super) display_range: (f32, f32),
    pub(super) colormap: Colormap,
    /// Colour stops for the dose-wash gradient (sorted ascending by dose_gy).
    /// When non-empty, the renderer interpolates between stops instead of
    /// using `colormap.map()`.
    pub(super) dose_stops: Arc<Vec<DoseColorStop>>,
}

// ── Registration overlay parameters ─────────────────────────────────────────

/// Parameters for the per-pixel registration overlay compositing.
/// All fields must be `Send` so they can be moved into the rayon closure.
pub(super) struct RegOverlayParams {
    pub(super) secondary_vol: Arc<ImageVolume>,
    pub(super) secondary_iop: [f32; 6],
    /// Primary-space → secondary-space transform (inverse of the REG matrix).
    pub(super) matrix_inv: [[f32; 4]; 4],
    pub(super) secondary_wc: f64,
    pub(super) secondary_ww: f64,
    pub(super) blend: f32,
    pub(super) show_primary: bool,
    pub(super) show_secondary: bool,
}

// ── Base-image override (registration swap) ──────────────────────────────────

/// Parameters for rendering an alternate image set as the *background* base,
/// resampled onto the reference (canvas) grid through a 4×4 transform. Unlike
/// `RegOverlayParams` this replaces the base pixels (mono windowed) rather than
/// fusing — the reference grid, overlays, and cursor are unchanged.
pub(super) struct BaseOverrideParams {
    pub(super) volume: Arc<ImageVolume>,
    pub(super) iop: [f32; 6],
    /// Reference-patient → base-patient transform (row-major, per-pixel lookup).
    pub(super) matrix_inv: [[f32; 4]; 4],
}

// ── Internal helpers ─────────────────────────────────────────────────────────

/// Bilinear sample of a volume at fractional voxel position (c, r) on slice z.
fn reg_sample_bilinear(vol: &ImageVolume, z: usize, c: f32, r: f32) -> f64 {
    let rows = vol.rows() as isize;
    let cols = vol.cols() as isize;
    let c0 = c.floor() as isize;
    let r0 = r.floor() as isize;
    let c1 = c0 + 1;
    let r1 = r0 + 1;
    let tc = (c - c.floor()) as f64;
    let tr = (r - r.floor()) as f64;
    let s = |ri: isize, ci: isize| -> f64 {
        if ri < 0 || ri >= rows || ci < 0 || ci >= cols {
            return 0.0;
        }
        vol.axial_slice(z)[[ri as usize, ci as usize]] as f64
    };
    s(r0, c0) * (1.0 - tr) * (1.0 - tc)
        + s(r0, c1) * (1.0 - tr) * tc
        + s(r1, c0) * tr * (1.0 - tc)
        + s(r1, c1) * tr * tc
}

// ── Overlay compositing ──────────────────────────────────────────────────────

/// Build a composited (blue primary + amber secondary) slice image.
///
/// For every pixel the function:
/// 1. Maps screen coords → primary voxel → patient coords (via primary IOP + origin)
/// 2. Applies `ov.matrix_inv` → secondary patient coords
/// 3. Looks up the secondary voxel via bilinear interpolation
/// 4. Composites blue (primary) and amber (secondary) using the blend weight
fn extract_slice_image_overlay(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    primary_wc: f64,
    primary_ww: f64,
    ov: &RegOverlayParams,
) -> egui::ColorImage {
    // ── Extract the primary slice data ────────────────────────────────────────
    let (rows, cols, primary_data): (usize, usize, Vec<f32>) = match plane {
        Plane::Axial => {
            let s = vol.axial_slice(cursor.axial_index());
            let r = s.shape()[0];
            let c = s.shape()[1];
            (r, c, s.as_slice().unwrap_or(&[]).to_vec())
        }
        Plane::Coronal => {
            let s = vol.coronal_slice(cursor.coronal_index());
            (s.shape()[0], s.shape()[1], s.into_raw_vec_and_offset().0)
        }
        Plane::Sagittal => {
            let s = vol.sagittal_slice(cursor.sagittal_index());
            (s.shape()[0], s.shape()[1], s.into_raw_vec_and_offset().0)
        }
    };

    // ── Primary geometry ──────────────────────────────────────────────────────
    let (dz, dy, dx) = vol.spacing;
    let origin = vol.origin;
    let col_dir = [primary_iop[0], primary_iop[1], primary_iop[2]]; // direction of increasing col
    let row_dir = [primary_iop[3], primary_iop[4], primary_iop[5]]; // direction of increasing row
    let normal = cross3(col_dir, row_dir);

    // ── Secondary geometry ────────────────────────────────────────────────────
    let sec_iop = ov.secondary_iop;
    let sec_col_dir = [sec_iop[0], sec_iop[1], sec_iop[2]];
    let sec_row_dir = [sec_iop[3], sec_iop[4], sec_iop[5]];
    let sec_normal = cross3(sec_col_dir, sec_row_dir);
    let (sec_dz, sec_dy, sec_dx) = ov.secondary_vol.spacing;
    let sec_origin = ov.secondary_vol.origin;
    let sec_nz = ov.secondary_vol.n_slices();

    // ── Window/level ─────────────────────────────────────────────────────────
    let p_lower = primary_wc - primary_ww / 2.0;
    let p_range = primary_ww.max(1.0);
    let s_lower = ov.secondary_wc - ov.secondary_ww / 2.0;
    let s_range = ov.secondary_ww.max(1.0);

    let m = ov.matrix_inv;

    let pixels: Vec<egui::epaint::Color32> = (0..(rows * cols))
        .into_par_iter()
        .map(|idx| {
            let sr = idx / cols; // screen row
            let sc = idx % cols; // screen col

            // Primary voxel coordinates.
            let (xv, yv, zv) = match plane {
                Plane::Axial => (sc, sr, cursor.axial_index()),
                Plane::Coronal => (sc, cursor.coronal_index(), sr),
                Plane::Sagittal => (cursor.sagittal_index(), sc, sr),
            };

            // Primary HU → normalised intensity.
            let p_hu = primary_data[sr * cols + sc];
            let p_norm = ((p_hu as f64 - p_lower) / p_range).clamp(0.0, 1.0);

            // Primary voxel → patient coordinates.
            let px = origin[0]
                + xv as f32 * dx * col_dir[0]
                + yv as f32 * dy * row_dir[0]
                + zv as f32 * dz * normal[0];
            let py = origin[1]
                + xv as f32 * dx * col_dir[1]
                + yv as f32 * dy * row_dir[1]
                + zv as f32 * dz * normal[1];
            let pz = origin[2]
                + xv as f32 * dx * col_dir[2]
                + yv as f32 * dy * row_dir[2]
                + zv as f32 * dz * normal[2];

            // Apply M_inv: primary patient → secondary patient space.
            let sx = m[0][0] * px + m[0][1] * py + m[0][2] * pz + m[0][3];
            let sy = m[1][0] * px + m[1][1] * py + m[1][2] * pz + m[1][3];
            let sz = m[2][0] * px + m[2][1] * py + m[2][2] * pz + m[2][3];

            // Secondary patient → voxel index.
            let sec_off = [sx - sec_origin[0], sy - sec_origin[1], sz - sec_origin[2]];
            let sec_z_f = dot3(sec_off, sec_normal) / sec_dz;
            let sec_z = sec_z_f.round() as isize;

            let s_norm: f64 = if sec_z < 0 || sec_z as usize >= sec_nz {
                0.0
            } else {
                let sec_z_us = sec_z as usize;
                // IPP of this secondary slice (uniformly spaced from origin).
                let sz_ipp = [
                    sec_origin[0] + sec_z_us as f32 * sec_dz * sec_normal[0],
                    sec_origin[1] + sec_z_us as f32 * sec_dz * sec_normal[1],
                    sec_origin[2] + sec_z_us as f32 * sec_dz * sec_normal[2],
                ];
                let off2 = [sx - sz_ipp[0], sy - sz_ipp[1], sz - sz_ipp[2]];
                let sec_c = dot3(off2, sec_col_dir) / sec_dx;
                let sec_r = dot3(off2, sec_row_dir) / sec_dy;
                let hu = reg_sample_bilinear(&ov.secondary_vol, sec_z_us, sec_c, sec_r);
                ((hu - s_lower) / s_range).clamp(0.0, 1.0)
            };

            // Blend weights.
            let (fw, sw) = match (ov.show_primary, ov.show_secondary) {
                (true, true) => ((1.0 - ov.blend) as f64, ov.blend as f64),
                (true, false) => (1.0, 0.0),
                (false, true) => (0.0, 1.0),
                (false, false) => (0.0, 0.0),
            };

            // Blue = primary, amber = secondary.
            let r = (1.0 * s_norm * sw).clamp(0.0, 1.0);
            let g = (0.35 * p_norm * fw + 0.75 * s_norm * sw).clamp(0.0, 1.0);
            let b = (1.0 * p_norm * fw).clamp(0.0, 1.0);

            egui::epaint::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
        })
        .collect();

    egui::ColorImage {
        size: [cols, rows],
        pixels,
        source_size: egui::epaint::vec2(cols as f32, rows as f32),
    }
}

// ── Dose-wash compositing ─────────────────────────────────────────────────────

/// Sampling quality used when compositing the dose overlay onto a slice image.
///
/// `NearestNeighbor` is used for interactive display (1 lookup per pixel).
/// `Trilinear` is reserved for point measurements where accuracy matters.
#[derive(Clone, Copy)]
pub(super) enum DoseSamplingMode {
    NearestNeighbor,
    Trilinear,
}

/// Nearest-neighbor sample of the dose volume at a continuous voxel position.
#[inline]
pub(super) fn dose_sample_nearest(vol: &ImageVolume, zf: f32, rf: f32, cf: f32) -> f32 {
    let z = zf.round() as isize;
    let r = rf.round() as isize;
    let c = cf.round() as isize;
    let nz = vol.n_slices() as isize;
    let nr = vol.rows() as isize;
    let nc = vol.cols() as isize;
    if z < 0 || z >= nz || r < 0 || r >= nr || c < 0 || c >= nc {
        return 0.0;
    }
    vol.axial_slice(z as usize)[[r as usize, c as usize]]
}

/// Trilinear sample of the dose volume at a continuous voxel position.
pub(super) fn dose_sample_trilinear(vol: &ImageVolume, zf: f32, rf: f32, cf: f32) -> f32 {
    let nz = vol.n_slices() as isize;
    let nr = vol.rows() as isize;
    let nc = vol.cols() as isize;

    let z0 = zf.floor() as isize;
    let z1 = z0 + 1;
    let r0 = rf.floor() as isize;
    let r1 = r0 + 1;
    let c0 = cf.floor() as isize;
    let c1 = c0 + 1;

    let tz = zf - zf.floor();
    let tr = rf - rf.floor();
    let tc = cf - cf.floor();

    let s = |z: isize, r: isize, c: isize| -> f32 {
        if z < 0 || z >= nz || r < 0 || r >= nr || c < 0 || c >= nc {
            return 0.0;
        }
        vol.axial_slice(z as usize)[[r as usize, c as usize]]
    };

    let c00 = s(z0, r0, c0) * (1.0 - tc) + s(z0, r0, c1) * tc;
    let c10 = s(z0, r1, c0) * (1.0 - tc) + s(z0, r1, c1) * tc;
    let c01 = s(z1, r0, c0) * (1.0 - tc) + s(z1, r0, c1) * tc;
    let c11 = s(z1, r1, c0) * (1.0 - tc) + s(z1, r1, c1) * tc;

    let c0_ = c00 * (1.0 - tr) + c10 * tr;
    let c1_ = c01 * (1.0 - tr) + c11 * tr;

    c0_ * (1.0 - tz) + c1_ * tz
}

/// Alpha-blend a dose-wash colormap colour over an existing RGBA pixel.
///
/// `primary_color` is RGB (each component in `[0, 255]`).
/// Returns the composited `Color32`.
#[inline]
fn blend_dose_pixel(primary: egui::Color32, dose_color: egui::Color32) -> egui::Color32 {
    let a = dose_color.a() as f32 / 255.0;
    let ia = 1.0 - a;
    egui::Color32::from_rgb(
        (primary.r() as f32 * ia + dose_color.r() as f32 * a) as u8,
        (primary.g() as f32 * ia + dose_color.g() as f32 * a) as u8,
        (primary.b() as f32 * ia + dose_color.b() as f32 * a) as u8,
    )
}

/// Composite a dose-wash overlay onto an already-computed `ColorImage` in parallel.
///
/// For every pixel the function:
/// 1. Maps primary voxel coordinates → patient space (via primary IOP + origin)
/// 2. Maps patient space → dose voxel coordinates (via dose IOP + origin + spacing)
/// 3. Samples the dose volume (nearest-neighbor or trilinear depending on `mode`)
/// 4. Maps the sampled value through the colormap and alpha-blends over the pixel
///
/// The compositing runs via `rayon::par_iter_mut` so it overlaps with whatever
/// else is in the rayon thread pool (e.g. structure cache building).
pub(super) fn composite_dose_overlay(
    image: &mut egui::ColorImage,
    primary_vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    dose: &DoseOverlayParams,
    mode: DoseSamplingMode,
) {
    let cols = image.size[0];
    let _rows = image.size[1];

    // Primary geometry.
    let (dz, dy, dx) = primary_vol.spacing;
    let p_origin = primary_vol.origin;
    let col_dir = [primary_iop[0], primary_iop[1], primary_iop[2]];
    let row_dir = [primary_iop[3], primary_iop[4], primary_iop[5]];
    let normal = cross3(col_dir, row_dir);

    image
        .pixels
        .par_iter_mut()
        .enumerate()
        .for_each(|(idx, pixel)| {
            let sr = idx / cols;
            let sc = idx % cols;

            // Primary voxel indices for this screen pixel.
            let (xv, yv, zv): (usize, usize, usize) = match plane {
                Plane::Axial => (sc, sr, cursor.axial_index()),
                Plane::Coronal => (sc, cursor.coronal_index(), sr),
                Plane::Sagittal => (cursor.sagittal_index(), sc, sr),
            };

            // Primary voxel → patient coordinates.
            let patient_mm = [
                p_origin[0]
                    + xv as f32 * dx * col_dir[0]
                    + yv as f32 * dy * row_dir[0]
                    + zv as f32 * dz * normal[0],
                p_origin[1]
                    + xv as f32 * dx * col_dir[1]
                    + yv as f32 * dy * row_dir[1]
                    + zv as f32 * dz * normal[1],
                p_origin[2]
                    + xv as f32 * dx * col_dir[2]
                    + yv as f32 * dy * row_dir[2]
                    + zv as f32 * dz * normal[2],
            ];

            *pixel = composite_dose_wash_pixel(*pixel, dose, patient_mm, mode);
        });
}

/// Composite a single dose-wash pixel over `base` for the patient-space point
/// `patient_mm`. Mirrors the per-pixel math in [`composite_dose_overlay`] but
/// works for an arbitrary sample point, so callers rendering planes that are not
/// axis-aligned — e.g. the MLC beam-plane view — can reuse the same dose colour
/// mapping. Returns `base` unchanged when the point falls outside the dose grid
/// or below the display threshold.
pub(super) fn composite_dose_wash_pixel(
    base: egui::Color32,
    dose: &DoseOverlayParams,
    patient_mm: [f32; 3],
    mode: DoseSamplingMode,
) -> egui::Color32 {
    // Dose geometry.
    let d_iop = dose.iop;
    let d_col_dir = [d_iop[0], d_iop[1], d_iop[2]];
    let d_row_dir = [d_iop[3], d_iop[4], d_iop[5]];
    let d_normal = cross3(d_col_dir, d_row_dir);
    let (d_dz, d_dy, d_dx) = dose.volume.spacing;
    let d_origin = dose.volume.origin;

    // Patient coordinates → dose voxel indices.
    let off = [
        patient_mm[0] - d_origin[0],
        patient_mm[1] - d_origin[1],
        patient_mm[2] - d_origin[2],
    ];
    let dc = dot3(off, d_col_dir) / d_dx;
    let dr = dot3(off, d_row_dir) / d_dy;
    let dz_f = dot3(off, d_normal) / d_dz;

    // Sample only if within dose grid bounds.
    // Trilinear needs a 1-voxel margin for its z1/r1/c1 neighbours; nearest does not.
    let nz = dose.volume.n_slices() as f32;
    let nr = dose.volume.rows() as f32;
    let nc = dose.volume.cols() as f32;
    let margin = match mode {
        DoseSamplingMode::Trilinear => 1.0,
        DoseSamplingMode::NearestNeighbor => 0.0,
    };
    if dz_f < 0.0
        || dz_f >= nz - margin
        || dr < 0.0
        || dr >= nr - margin
        || dc < 0.0
        || dc >= nc - margin
    {
        return base;
    }

    let val = match mode {
        DoseSamplingMode::NearestNeighbor => dose_sample_nearest(&dose.volume, dz_f, dr, dc),
        DoseSamplingMode::Trilinear => dose_sample_trilinear(&dose.volume, dz_f, dr, dc),
    };

    // Pixels below the minimum display threshold are transparent.
    let (d_min, d_max) = dose.display_range;
    if val < d_min {
        return base;
    }
    let d_range = (d_max - d_min).max(1e-6);

    let color = if !dose.dose_stops.is_empty() {
        interpolate_dose_stop_color(val, &dose.dose_stops, dose.alpha)
    } else {
        let t = ((val - d_min) / d_range).clamp(0.0, 1.0);
        dose.colormap.map(t, dose.alpha)
    };

    if color.a() == 0 {
        return base;
    }

    blend_dose_pixel(base, color)
}

/// Linearly interpolate an RGBA colour from the configured dose-wash stops.
fn interpolate_dose_stop_color(dose_gy: f32, stops: &[DoseColorStop], alpha: f32) -> egui::Color32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0) as u8;

    if stops.len() == 1 {
        let c = stops[0].color;
        return egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a);
    }

    // Clamp to the stop range.
    if dose_gy <= stops[0].dose_gy {
        let c = stops[0].color;
        return egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a);
    }
    if dose_gy >= stops[stops.len() - 1].dose_gy {
        let c = stops[stops.len() - 1].color;
        return egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a);
    }

    // Find the bracket.
    for i in 0..stops.len() - 1 {
        let lo = &stops[i];
        let hi = &stops[i + 1];
        if dose_gy >= lo.dose_gy && dose_gy <= hi.dose_gy {
            let span = (hi.dose_gy - lo.dose_gy).max(1e-6);
            let t = (dose_gy - lo.dose_gy) / span;
            let r = (lo.color.r() as f32 + t * (hi.color.r() as f32 - lo.color.r() as f32)) as u8;
            let g = (lo.color.g() as f32 + t * (hi.color.g() as f32 - lo.color.g() as f32)) as u8;
            let b = (lo.color.b() as f32 + t * (hi.color.b() as f32 - lo.color.b() as f32)) as u8;
            return egui::Color32::from_rgba_unmultiplied(r, g, b, a);
        }
    }

    egui::Color32::TRANSPARENT
}

/// Render an alternate image set onto the reference grid as a mono background.
///
/// For every screen pixel: reference voxel → reference patient mm (via the
/// reference `origin`/`iop`/`spacing`), apply `base.matrix_inv` → base patient
/// mm, sample the base volume (nearest slice + bilinear in-plane), window with
/// `wc`/`ww`. The reference grid (and therefore all overlays anchored to it) is
/// untouched — only the pixels change.
fn extract_slice_image_base_transformed(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    wc: f64,
    ww: f64,
    base: &BaseOverrideParams,
) -> egui::ColorImage {
    let (rows, cols) = match plane {
        Plane::Axial => {
            let s = vol.axial_slice(cursor.axial_index());
            (s.shape()[0], s.shape()[1])
        }
        Plane::Coronal => {
            let s = vol.coronal_slice(cursor.coronal_index());
            (s.shape()[0], s.shape()[1])
        }
        Plane::Sagittal => {
            let s = vol.sagittal_slice(cursor.sagittal_index());
            (s.shape()[0], s.shape()[1])
        }
    };

    // Reference geometry.
    let (dz, dy, dx) = vol.spacing;
    let origin = vol.origin;
    let col_dir = [primary_iop[0], primary_iop[1], primary_iop[2]];
    let row_dir = [primary_iop[3], primary_iop[4], primary_iop[5]];
    let normal = cross3(col_dir, row_dir);

    // Base (alternate) geometry.
    let b_iop = base.iop;
    let b_col = [b_iop[0], b_iop[1], b_iop[2]];
    let b_row = [b_iop[3], b_iop[4], b_iop[5]];
    let b_normal = cross3(b_col, b_row);
    let (b_dz, b_dy, b_dx) = base.volume.spacing;
    let b_origin = base.volume.origin;
    let b_nz = base.volume.n_slices();

    let lower = wc - ww / 2.0;
    let range = ww.max(1.0);
    let m = base.matrix_inv;

    let pixels: Vec<egui::epaint::Color32> = (0..(rows * cols))
        .into_par_iter()
        .map(|idx| {
            let sr = idx / cols;
            let sc = idx % cols;
            let (xv, yv, zv) = match plane {
                Plane::Axial => (sc, sr, cursor.axial_index()),
                Plane::Coronal => (sc, cursor.coronal_index(), sr),
                Plane::Sagittal => (cursor.sagittal_index(), sc, sr),
            };

            // Reference voxel → reference patient.
            let px = origin[0]
                + xv as f32 * dx * col_dir[0]
                + yv as f32 * dy * row_dir[0]
                + zv as f32 * dz * normal[0];
            let py = origin[1]
                + xv as f32 * dx * col_dir[1]
                + yv as f32 * dy * row_dir[1]
                + zv as f32 * dz * normal[1];
            let pz = origin[2]
                + xv as f32 * dx * col_dir[2]
                + yv as f32 * dy * row_dir[2]
                + zv as f32 * dz * normal[2];

            // Reference patient → base patient.
            let bx = m[0][0] * px + m[0][1] * py + m[0][2] * pz + m[0][3];
            let by = m[1][0] * px + m[1][1] * py + m[1][2] * pz + m[1][3];
            let bz = m[2][0] * px + m[2][1] * py + m[2][2] * pz + m[2][3];

            // Base patient → base voxel (nearest slice + bilinear in-plane).
            let off = [bx - b_origin[0], by - b_origin[1], bz - b_origin[2]];
            let z_f = dot3(off, b_normal) / b_dz;
            let z = z_f.round() as isize;
            let norm = if z < 0 || z as usize >= b_nz {
                0.0
            } else {
                let z_us = z as usize;
                let z_ipp = [
                    b_origin[0] + z_us as f32 * b_dz * b_normal[0],
                    b_origin[1] + z_us as f32 * b_dz * b_normal[1],
                    b_origin[2] + z_us as f32 * b_dz * b_normal[2],
                ];
                let off2 = [bx - z_ipp[0], by - z_ipp[1], bz - z_ipp[2]];
                let c = dot3(off2, b_col) / b_dx;
                let r = dot3(off2, b_row) / b_dy;
                let hu = reg_sample_bilinear(&base.volume, z_us, c, r);
                ((hu - lower) / range).clamp(0.0, 1.0)
            };

            let g = (norm * 255.0) as u8;
            egui::epaint::Color32::from_rgb(g, g, g)
        })
        .collect();

    egui::ColorImage {
        size: [cols, rows],
        pixels,
        source_size: egui::epaint::vec2(cols as f32, rows as f32),
    }
}

// ── Public slice extraction API ──────────────────────────────────────────────

/// Extract the appropriate 2-D slice from the volume and apply W/L windowing.
///
/// If `reg_overlay` is present the slice is composited blue+amber (registration).
/// If `dose_overlay` is present the dose-wash is alpha-blended on top afterwards.
/// Both overlays may be active simultaneously.
#[allow(clippy::too_many_arguments)]
pub(super) fn extract_slice_image(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    wc: f64,
    ww: f64,
    zoom: f32,
    reg_overlay: Option<&RegOverlayParams>,
    dose_overlay: Option<&DoseOverlayParams>,
    base_override: Option<&BaseOverrideParams>,
) -> egui::ColorImage {
    let mut img = if let Some(base) = base_override {
        // An alternate image set is selected: fill the base from it, resampled
        // onto the reference grid. (Mutually exclusive with the fusion overlay.)
        extract_slice_image_base_transformed(vol, primary_iop, cursor, plane, wc, ww, base)
    } else if let Some(ov) = reg_overlay {
        extract_slice_image_overlay(vol, primary_iop, cursor, plane, wc, ww, ov)
    } else {
        match plane {
            Plane::Axial => {
                let slice = vol.axial_slice(cursor.axial_index());
                let rows = slice.shape()[0];
                let cols = slice.shape()[1];
                hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
            }
            Plane::Coronal => {
                let slice = vol.coronal_slice(cursor.coronal_index());
                let rows = slice.shape()[0];
                let cols = slice.shape()[1];
                hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
            }
            Plane::Sagittal => {
                let slice = vol.sagittal_slice(cursor.sagittal_index());
                let rows = slice.shape()[0];
                let cols = slice.shape()[1];
                hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
            }
        }
    };

    // Dose-wash: alpha-blend over the already-composited image in parallel.
    // Use nearest-neighbor when zoomed out (≤1×) or at normal zoom for interactive speed;
    // switch to trilinear when zoomed in so the wash stays smooth at large magnifications.
    if let Some(dose) = dose_overlay {
        let mode = if zoom > 1.0 {
            DoseSamplingMode::Trilinear
        } else {
            DoseSamplingMode::NearestNeighbor
        };
        composite_dose_overlay(&mut img, vol, primary_iop, cursor, plane, dose, mode);
    }

    img
}

/// Physical size of a plane's image in mm: `(width_mm, height_mm)`.
///
/// `spacing` is `(dz, dy, dx)` in mm.
#[inline]
pub(super) fn plane_phys_size(
    plane: Plane,
    nz: usize,
    ny: usize,
    nx: usize,
    (dz, dy, dx): (f32, f32, f32),
) -> (f32, f32) {
    match plane {
        Plane::Axial => (nx as f32 * dx, ny as f32 * dy),
        Plane::Coronal => (nx as f32 * dx, nz as f32 * dz),
        Plane::Sagittal => (ny as f32 * dy, nz as f32 * dz),
    }
}

/// Scale factor (screen pixels per mm) that fits the physical image into
/// `rect` while preserving the correct physical aspect ratio.
#[inline]
pub(super) fn fit_scale_phys(phys_w: f32, phys_h: f32, rect: Rect) -> f32 {
    if phys_w <= 0.0 || phys_h <= 0.0 {
        return 1.0;
    }
    (rect.width() / phys_w).min(rect.height() / phys_h)
}

/// The in-plane cursor position in mm, used to pan the image so the cursor
/// maps to the viewport centre.
///
/// Returns `(u_mm, v_mm)` where u is horizontal and v is vertical on screen.
/// `spacing` is `(dz, dy, dx)` in mm.
#[inline]
pub(super) fn in_plane_cursor_mm(
    cursor: Cursor3D,
    plane: Plane,
    (dz, dy, dx): (f32, f32, f32),
) -> (f32, f32) {
    match plane {
        Plane::Axial => (cursor.x * dx, cursor.y * dy),
        Plane::Coronal => (cursor.x * dx, cursor.z * dz),
        Plane::Sagittal => (cursor.y * dy, cursor.z * dz),
    }
}
