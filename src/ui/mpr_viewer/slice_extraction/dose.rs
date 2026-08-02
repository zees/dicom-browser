use rayon::prelude::*;

use crate::model::{Cursor3D, DoseColorStop, ImageVolume};

use super::super::geometry::{cross3, dot3};
use super::super::types::Plane;
use super::params::{DoseOverlayParams, DoseSamplingMode};

// ── Dose-wash compositing ─────────────────────────────────────────────────────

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
pub(in crate::ui::mpr_viewer) fn dose_sample_trilinear(
    vol: &ImageVolume,
    zf: f32,
    rf: f32,
    cf: f32,
) -> f32 {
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
pub(in crate::ui::mpr_viewer) fn composite_dose_wash_pixel(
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
