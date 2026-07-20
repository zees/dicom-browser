use rayon::prelude::*;

use crate::model::{Cursor3D, ImageVolume};

use super::super::geometry::{cross3, dot3};
use super::super::types::Plane;
use super::params::BaseOverrideParams;
use super::registration::reg_sample_bilinear;

/// Render an alternate image set onto the reference grid as a mono background.
///
/// For every screen pixel: reference voxel → reference patient mm (via the
/// reference `origin`/`iop`/`spacing`), apply `base.matrix_inv` → base patient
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
