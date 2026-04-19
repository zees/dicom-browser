// ---------------------------------------------------------------------------
// Slice extraction and registration overlay compositing.
//
// All functions here are pure computation — no egui UI, no structure concerns.
// ---------------------------------------------------------------------------

use std::sync::Arc;

use egui::Rect;
use rayon::prelude::*;

use crate::volume::{windowing::hu_slice_to_color_image, Cursor3D, ImageVolume};

use super::geometry::{cross3, dot3};
use super::types::Plane;

// ── Registration overlay parameters ─────────────────────────────────────────

/// Parameters for the per-pixel registration overlay compositing.
/// All fields must be `Send` so they can be moved into the rayon closure.
pub(super) struct RegOverlayParams {
    pub(super) secondary_vol: Arc<ImageVolume>,
    pub(super) secondary_iop: [f32; 6],
    /// Primary-space → secondary-space transform (inverse of the REG matrix).
    pub(super) matrix_inv:    [[f32; 4]; 4],
    pub(super) secondary_wc:  f64,
    pub(super) secondary_ww:  f64,
    pub(super) blend:         f32,
    pub(super) show_primary:  bool,
    pub(super) show_secondary: bool,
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
        if ri < 0 || ri >= rows || ci < 0 || ci >= cols { return 0.0; }
        vol.axial_slice(z)[[ri as usize, ci as usize]] as f64
    };
    s(r0,c0)*(1.0-tr)*(1.0-tc) + s(r0,c1)*(1.0-tr)*tc
    + s(r1,c0)*tr*(1.0-tc)     + s(r1,c1)*tr*tc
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
            let r = s.shape()[0]; let c = s.shape()[1];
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
    let origin       = vol.origin;
    let col_dir = [primary_iop[0], primary_iop[1], primary_iop[2]]; // direction of increasing col
    let row_dir = [primary_iop[3], primary_iop[4], primary_iop[5]]; // direction of increasing row
    let normal  = cross3(col_dir, row_dir);

    // ── Secondary geometry ────────────────────────────────────────────────────
    let sec_iop     = ov.secondary_iop;
    let sec_col_dir = [sec_iop[0], sec_iop[1], sec_iop[2]];
    let sec_row_dir = [sec_iop[3], sec_iop[4], sec_iop[5]];
    let sec_normal  = cross3(sec_col_dir, sec_row_dir);
    let (sec_dz, sec_dy, sec_dx) = ov.secondary_vol.spacing;
    let sec_origin  = ov.secondary_vol.origin;
    let sec_nz      = ov.secondary_vol.n_slices();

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
                Plane::Axial    => (sc, sr, cursor.axial_index()),
                Plane::Coronal  => (sc, cursor.coronal_index(), sr),
                Plane::Sagittal => (cursor.sagittal_index(), sc, sr),
            };

            // Primary HU → normalised intensity.
            let p_hu   = primary_data[sr * cols + sc];
            let p_norm = ((p_hu as f64 - p_lower) / p_range).clamp(0.0, 1.0);

            // Primary voxel → patient coordinates.
            let px = origin[0] + xv as f32 * dx * col_dir[0]
                               + yv as f32 * dy * row_dir[0]
                               + zv as f32 * dz * normal[0];
            let py = origin[1] + xv as f32 * dx * col_dir[1]
                               + yv as f32 * dy * row_dir[1]
                               + zv as f32 * dz * normal[1];
            let pz = origin[2] + xv as f32 * dx * col_dir[2]
                               + yv as f32 * dy * row_dir[2]
                               + zv as f32 * dz * normal[2];

            // Apply M_inv: primary patient → secondary patient space.
            let sx = m[0][0]*px + m[0][1]*py + m[0][2]*pz + m[0][3];
            let sy = m[1][0]*px + m[1][1]*py + m[1][2]*pz + m[1][3];
            let sz = m[2][0]*px + m[2][1]*py + m[2][2]*pz + m[2][3];

            // Secondary patient → voxel index.
            let sec_off = [sx - sec_origin[0], sy - sec_origin[1], sz - sec_origin[2]];
            let sec_z_f = dot3(sec_off, sec_normal) / sec_dz;
            let sec_z   = sec_z_f.round() as isize;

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
                (true,  true)  => ((1.0 - ov.blend) as f64, ov.blend as f64),
                (true,  false) => (1.0, 0.0),
                (false, true)  => (0.0, 1.0),
                (false, false) => (0.0, 0.0),
            };

            // Blue = primary, amber = secondary.
            let r = (               1.0  * s_norm * sw).clamp(0.0, 1.0);
            let g = (0.35 * p_norm * fw + 0.75 * s_norm * sw).clamp(0.0, 1.0);
            let b = (1.0  * p_norm * fw                     ).clamp(0.0, 1.0);

            egui::epaint::Color32::from_rgb(
                (r * 255.0) as u8,
                (g * 255.0) as u8,
                (b * 255.0) as u8,
            )
        })
        .collect();

    egui::ColorImage {
        size:        [cols, rows],
        pixels,
        source_size: egui::epaint::vec2(cols as f32, rows as f32),
    }
}

// ── Public slice extraction API ──────────────────────────────────────────────

/// Extract the appropriate 2-D slice from the volume and apply W/L windowing.
pub(super) fn extract_slice_image(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    wc: f64,
    ww: f64,
    overlay: Option<&RegOverlayParams>,
) -> egui::ColorImage {
    if let Some(ov) = overlay {
        return extract_slice_image_overlay(vol, primary_iop, cursor, plane, wc, ww, ov);
    }
    match plane {
        Plane::Axial => {
            let slice = vol.axial_slice(cursor.axial_index());
            let rows  = slice.shape()[0];
            let cols  = slice.shape()[1];
            hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
        }
        Plane::Coronal => {
            let slice = vol.coronal_slice(cursor.coronal_index());
            let rows  = slice.shape()[0];
            let cols  = slice.shape()[1];
            hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
        }
        Plane::Sagittal => {
            let slice = vol.sagittal_slice(cursor.sagittal_index());
            let rows  = slice.shape()[0];
            let cols  = slice.shape()[1];
            hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
        }
    }
}

/// Physical size of a plane's image in mm: `(width_mm, height_mm)`.
///
/// `spacing` is `(dz, dy, dx)` in mm.
#[inline]
pub(super) fn plane_phys_size(
    plane: Plane,
    nz: usize, ny: usize, nx: usize,
    (dz, dy, dx): (f32, f32, f32),
) -> (f32, f32) {
    match plane {
        Plane::Axial    => (nx as f32 * dx, ny as f32 * dy),
        Plane::Coronal  => (nx as f32 * dx, nz as f32 * dz),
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
        Plane::Axial    => (cursor.x * dx, cursor.y * dy),
        Plane::Coronal  => (cursor.x * dx, cursor.z * dz),
        Plane::Sagittal => (cursor.y * dy, cursor.z * dz),
    }
}
