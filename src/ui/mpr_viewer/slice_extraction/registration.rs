use rayon::prelude::*;

use crate::model::{Cursor3D, ImageVolume};

use super::super::geometry::{cross3, dot3};
use super::super::types::Plane;
use super::params::RegOverlayParams;
use super::{ReformatPixels, nearest_acquired_slot};

// ── Internal helpers ─────────────────────────────────────────────────────────

/// Bilinear sample of a volume at fractional voxel position (c, r) on slice z.
pub(super) fn reg_sample_bilinear(vol: &ImageVolume, z: usize, c: f32, r: f32) -> f64 {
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
/// 2. Applies `ov.mapping` (rigid `M_inv` or the deformation field) →
///    secondary patient coords; no mapping = no secondary data
/// 3. Looks up the secondary voxel via bilinear interpolation
/// 4. Composites blue (primary) and amber (secondary) using the blend weight
#[allow(clippy::too_many_arguments)]
pub(super) fn extract_slice_image_overlay(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    primary_wc: f64,
    primary_ww: f64,
    interpolate: bool,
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
            let s = vol.coronal_reformat(cursor.coronal_index(), interpolate);
            (s.shape()[0], s.shape()[1], s.into_raw_vec_and_offset().0)
        }
        Plane::Sagittal => {
            let s = vol.sagittal_reformat(cursor.sagittal_index(), interpolate);
            (s.shape()[0], s.shape()[1], s.into_raw_vec_and_offset().0)
        }
    };

    // ── Primary geometry: output pixel → patient mm ───────────────────────────
    let pixels_at = ReformatPixels::new(vol, primary_iop, cursor, plane);

    // ── Secondary geometry ────────────────────────────────────────────────────
    let sec_iop = ov.secondary_iop;
    let sec_col_dir = [sec_iop[0], sec_iop[1], sec_iop[2]];
    let sec_row_dir = [sec_iop[3], sec_iop[4], sec_iop[5]];
    let sec_normal = cross3(sec_col_dir, sec_row_dir);
    let sec_geom = &ov.secondary_vol.geometry;
    let (sec_dy, sec_dx) = (sec_geom.row_mm(), sec_geom.col_mm());
    let sec_origin = ov.secondary_vol.origin;

    // ── Window/level ─────────────────────────────────────────────────────────
    let p_lower = primary_wc - primary_ww / 2.0;
    let p_range = primary_ww.max(1.0);
    let s_lower = ov.secondary_wc - ov.secondary_ww / 2.0;
    let s_range = ov.secondary_ww.max(1.0);

    let pixels: Vec<egui::epaint::Color32> = (0..(rows * cols))
        .into_par_iter()
        .map(|idx| {
            let sr = idx / cols; // screen row
            let sc = idx % cols; // screen col

            // Primary HU → normalised intensity.
            let p_hu = primary_data[sr * cols + sc];
            let p_norm = ((p_hu as f64 - p_lower) / p_range).clamp(0.0, 1.0);

            // Primary output pixel → patient coordinates.
            let [px, py, pz] = pixels_at.patient(sr, sc);

            // Primary patient → secondary patient space (rigid M_inv, or
            // the deformation field). Both sides are patient mm: no
            // MPR-local shift is involved. `None` = no secondary data here.
            let s_norm: f64 = (|| {
                let [sx, sy, sz] = ov.mapping.map([px, py, pz])?;
                // Secondary patient → nearest acquired slice.
                let sec_off = [sx - sec_origin[0], sy - sec_origin[1], sz - sec_origin[2]];
                let (sec_z_us, sec_z_mm) =
                    nearest_acquired_slot(sec_geom, dot3(sec_off, sec_normal))?;
                // Position of that secondary slice.
                let sz_ipp: [f32; 3] =
                    std::array::from_fn(|k| sec_origin[k] + sec_z_mm * sec_normal[k]);
                let off2 = [sx - sz_ipp[0], sy - sz_ipp[1], sz - sz_ipp[2]];
                let sec_c = dot3(off2, sec_col_dir) / sec_dx;
                let sec_r = dot3(off2, sec_row_dir) / sec_dy;
                let hu = reg_sample_bilinear(&ov.secondary_vol, sec_z_us, sec_c, sec_r);
                Some(((hu - s_lower) / s_range).clamp(0.0, 1.0))
            })()
            .unwrap_or(0.0);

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
