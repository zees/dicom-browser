use rayon::prelude::*;

use crate::model::{DoseColorStop, ImageVolume};

use super::super::geometry::{cross3, dot3};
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

/// Alpha-blend a dose-wash colour over an opaque pixel ("over" operator).
///
/// `dose_color` is a premultiplied `Color32`, exactly as egui would blend the
/// same colour drawn as a separate layer — so the beam-plane view (which bakes
/// the wash in) matches the MPR viewports (which draw it on top).
#[inline]
fn blend_dose_pixel(primary: egui::Color32, dose_color: egui::Color32) -> egui::Color32 {
    let ia = 1.0 - dose_color.a() as f32 / 255.0;
    egui::Color32::from_rgb(
        (primary.r() as f32 * ia + dose_color.r() as f32) as u8,
        (primary.g() as f32 * ia + dose_color.g() as f32) as u8,
        (primary.b() as f32 * ia + dose_color.b() as f32) as u8,
    )
}

/// Render the dose wash as a transparent RGBA layer of `size = [w, h]` texels.
///
/// The sample point of texel `(i, j)` (at its centre) is the affine
/// `p00 + i·step_x + j·step_y` in patient mm, so the layer can be laid out at
/// screen resolution independently of the image grid underneath. Texels outside
/// the dose grid or below the display threshold stay fully transparent.
pub(in crate::ui::mpr_viewer) fn render_dose_layer(
    dose: &DoseOverlayParams,
    size: [usize; 2],
    p00: [f32; 3],
    step_x: [f32; 3],
    step_y: [f32; 3],
) -> egui::ColorImage {
    let [w, h] = size;
    let mut pixels = vec![egui::Color32::TRANSPARENT; w * h];
    pixels
        .par_chunks_mut(w.max(1))
        .enumerate()
        .for_each(|(j, row)| {
            let jf = j as f32;
            let row0 = [
                p00[0] + jf * step_y[0],
                p00[1] + jf * step_y[1],
                p00[2] + jf * step_y[2],
            ];
            for (i, px) in row.iter_mut().enumerate() {
                let i = i as f32;
                let p = [
                    row0[0] + i * step_x[0],
                    row0[1] + i * step_x[1],
                    row0[2] + i * step_x[2],
                ];
                if let Some(c) = dose_wash_color(dose, p, DoseSamplingMode::Trilinear) {
                    *px = c;
                }
            }
        });
    egui::ColorImage {
        size,
        pixels,
        source_size: egui::vec2(w as f32, h as f32),
    }
}

/// Composite a single dose-wash pixel over `base` for the patient-space point
/// `patient_mm`. Used by views that bake the wash into their image — e.g. the
/// MLC beam-plane view. Returns `base` unchanged when the point falls outside
/// the dose grid or below the display threshold.
pub(in crate::ui::mpr_viewer) fn composite_dose_wash_pixel(
    base: egui::Color32,
    dose: &DoseOverlayParams,
    patient_mm: [f32; 3],
    mode: DoseSamplingMode,
) -> egui::Color32 {
    match dose_wash_color(dose, patient_mm, mode) {
        Some(c) => blend_dose_pixel(base, c),
        None => base,
    }
}

/// The dose-wash colour (premultiplied, carrying the wash alpha) at the
/// patient-space point `patient_mm`, or `None` where nothing is drawn: outside
/// the dose grid, below the display threshold, or at zero opacity.
fn dose_wash_color(
    dose: &DoseOverlayParams,
    patient_mm: [f32; 3],
    mode: DoseSamplingMode,
) -> Option<egui::Color32> {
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

    // Sample only inside the grid's footprint: each voxel covers half a voxel
    // either side of its centre. Trilinear clamps into the outermost centres
    // there, which also keeps a single-plane dose (nz = 1) visible.
    let nz = dose.volume.n_slices() as f32;
    let nr = dose.volume.rows() as f32;
    let nc = dose.volume.cols() as f32;
    let inside = |f: f32, n: f32| f >= -0.5 && f < n - 0.5;
    if !(inside(dz_f, nz) && inside(dr, nr) && inside(dc, nc)) {
        return None;
    }

    let val = match mode {
        DoseSamplingMode::NearestNeighbor => dose_sample_nearest(&dose.volume, dz_f, dr, dc),
        DoseSamplingMode::Trilinear => dose_sample_trilinear(
            &dose.volume,
            dz_f.clamp(0.0, nz - 1.0),
            dr.clamp(0.0, nr - 1.0),
            dc.clamp(0.0, nc - 1.0),
        ),
    };

    // Pixels below the minimum display threshold are transparent.
    let (d_min, d_max) = dose.display_range;
    if val < d_min {
        return None;
    }
    let d_range = (d_max - d_min).max(1e-6);

    let color = if !dose.dose_stops.is_empty() {
        interpolate_dose_stop_color(val, &dose.dose_stops, dose.alpha)
    } else {
        let t = ((val - d_min) / d_range).clamp(0.0, 1.0);
        dose.colormap.map(t, dose.alpha)
    };

    (color.a() != 0).then_some(color)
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
