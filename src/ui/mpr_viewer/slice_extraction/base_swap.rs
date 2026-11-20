use rayon::prelude::*;

use crate::model::{Cursor3D, ImageVolume};

use super::super::geometry::{cross3, dot3};
use super::super::types::Plane;
use super::params::BaseOverrideParams;
use super::registration::reg_sample_bilinear;
use super::{ReformatPixels, nearest_acquired_slot};

/// Render an alternate image set onto the reference grid as a mono background.
///
/// For every screen pixel: reference pixel → reference patient mm (via the
/// reference `origin`/`iop`/geometry), apply `base.matrix_inv` → base patient
/// mm, sample the base volume (nearest slice + bilinear in-plane), window with
/// `wc`/`ww`. The reference grid (and therefore all overlays anchored to it) is
/// untouched — only the pixels change.
pub(super) fn extract_slice_image_base_transformed(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    wc: f64,
    ww: f64,
    base: &BaseOverrideParams,
) -> egui::ColorImage {
    // The reference grid's image shape: the native slice or the reformat
    // raster, so the overlays anchored to it stay put.
    let raster_rows = vol.geometry.reformat_raster().rows;
    let (rows, cols) = match plane {
        Plane::Axial => (vol.rows(), vol.cols()),
        Plane::Coronal => (raster_rows, vol.cols()),
        Plane::Sagittal => (raster_rows, vol.rows()),
    };

    // Reference geometry: output pixel → reference patient mm.
    let pixels_at = ReformatPixels::new(vol, primary_iop, cursor, plane);

    // Base (alternate) geometry.
    let b_iop = base.iop;
    let b_col = [b_iop[0], b_iop[1], b_iop[2]];
    let b_row = [b_iop[3], b_iop[4], b_iop[5]];
    let b_normal = cross3(b_col, b_row);
    let b_geom = &base.volume.geometry;
    let (b_dy, b_dx) = (b_geom.row_mm(), b_geom.col_mm());
    let b_origin = base.volume.origin;

    let lower = wc - ww / 2.0;
    let range = ww.max(1.0);
    let m = base.matrix_inv;

    let pixels: Vec<egui::epaint::Color32> = (0..(rows * cols))
        .into_par_iter()
        .map(|idx| {
            let sr = idx / cols;
            let sc = idx % cols;

            // Reference pixel → reference patient.
            let [px, py, pz] = pixels_at.patient(sr, sc);

            // Reference patient → base patient.
            let bx = m[0][0] * px + m[0][1] * py + m[0][2] * pz + m[0][3];
            let by = m[1][0] * px + m[1][1] * py + m[1][2] * pz + m[1][3];
            let bz = m[2][0] * px + m[2][1] * py + m[2][2] * pz + m[2][3];

            // Base patient → base voxel (nearest slice + bilinear in-plane).
            let off = [bx - b_origin[0], by - b_origin[1], bz - b_origin[2]];
            let norm =
                if let Some((z_us, z_mm)) = nearest_acquired_slot(b_geom, dot3(off, b_normal)) {
                    let z_ipp: [f32; 3] = std::array::from_fn(|k| b_origin[k] + z_mm * b_normal[k]);
                    let off2 = [bx - z_ipp[0], by - z_ipp[1], bz - z_ipp[2]];
                    let c = dot3(off2, b_col) / b_dx;
                    let r = dot3(off2, b_row) / b_dy;
                    let hu = reg_sample_bilinear(&base.volume, z_us, c, r);
                    ((hu - lower) / range).clamp(0.0, 1.0)
                } else {
                    0.0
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
