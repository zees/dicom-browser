// ---------------------------------------------------------------------------
// Slice extraction and registration overlay compositing.
//
// All functions here are pure computation — no egui UI, no structure concerns.
// ---------------------------------------------------------------------------

use egui::Rect;

use crate::model::{Cursor3D, ImageVolume, windowing::hu_slice_to_color_image};

use super::types::Plane;

mod base_swap;
mod dose;
mod params;
mod registration;

pub(super) use dose::{
    DoseGridMap, composite_dose_wash_pixel, dose_sample, dose_sample_trilinear, render_dose_layer,
};
pub(super) use params::{BaseOverrideParams, DoseOverlayParams, RegOverlayParams};

// ── Public slice extraction API ──────────────────────────────────────────────

/// Extract the appropriate 2-D slice from the volume and apply W/L windowing.
///
/// If `reg_overlay` is present the slice is composited blue+amber (registration).
/// The dose wash is not part of this image: it is drawn on top as its own
/// screen-resolution layer (see `dose_layer`), so it stays sharp regardless of
/// the image grid and texture filter.
#[allow(clippy::too_many_arguments)]
pub(super) fn extract_slice_image(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    wc: f64,
    ww: f64,
    reg_overlay: Option<&RegOverlayParams>,
    base_override: Option<&BaseOverrideParams>,
) -> egui::ColorImage {
    if let Some(base) = base_override {
        // An alternate image set is selected: fill the base from it, resampled
        // onto the reference grid. (Mutually exclusive with the fusion overlay.)
        base_swap::extract_slice_image_base_transformed(
            vol,
            primary_iop,
            cursor,
            plane,
            wc,
            ww,
            base,
        )
    } else if let Some(ov) = reg_overlay {
        registration::extract_slice_image_overlay(vol, primary_iop, cursor, plane, wc, ww, ov)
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
    }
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

/// Where a plane's slice image sits in display mm (the space in which
/// `screen = origin + mm · scale`, `v` before `v_flip` is applied).
///
/// Every overlay places voxel `i` at `i · d` — the DICOM convention, where
/// ImagePositionPatient is the *centre* of the first pixel. So the image's
/// pixel `i` must be centred there too, covering `[(i − ½)·d, (i + ½)·d]`:
/// the rectangle starts half a voxel before 0, not at 0. Under `v_flip` the
/// vertical axis runs the other way (`v_raw = phys_h − v`), so the half-voxel
/// shift there is downwards.
pub(super) fn slice_image_rect_mm(
    plane: Plane,
    (dz, dy, dx): (f32, f32, f32),
    phys_w: f32,
    phys_h: f32,
    v_flip: bool,
) -> Rect {
    let (du, dv) = match plane {
        Plane::Axial => (dx, dy),
        Plane::Coronal => (dx, dz),
        Plane::Sagittal => (dy, dz),
    };
    let top = if v_flip { 0.5 * dv } else { -0.5 * dv };
    Rect::from_min_size(
        egui::Pos2::new(-0.5 * du, top),
        egui::Vec2::new(phys_w, phys_h),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Screen-v (before scale/origin) of display-mm `v`, as the overlays map it.
    fn v_raw(v: f32, v_flip: bool, phys_h: f32) -> f32 {
        if v_flip { phys_h - v } else { v }
    }

    /// The centre of image pixel `(i, j)` must land exactly where an overlay
    /// draws the voxel-centre point `(i·du, j·dv)` — in every plane, flipped or
    /// not, with non-square pixels so a swapped axis would show.
    #[test]
    fn slice_image_pixel_centres_match_overlay_voxel_centres() {
        let (nz, ny, nx) = (7_usize, 5_usize, 4_usize);
        let spacing = (2.5_f32, 1.2_f32, 0.8_f32);
        let (dz, dy, dx) = spacing;
        for (plane, du, dv, nu, nv) in [
            (Plane::Axial, dx, dy, nx, ny),
            (Plane::Coronal, dx, dz, nx, nz),
            (Plane::Sagittal, dy, dz, ny, nz),
        ] {
            let v_flip = matches!(plane, Plane::Coronal | Plane::Sagittal);
            let (phys_w, phys_h) = plane_phys_size(plane, nz, ny, nx, spacing);
            let r = slice_image_rect_mm(plane, spacing, phys_w, phys_h, v_flip);
            for i in 0..nu {
                for j in 0..nv {
                    // Pixel (i, j) of the texture; under v_flip the texture is
                    // drawn upside down, so texture row j sits at screen row
                    // nv − 1 − j.
                    let col = i as f32;
                    let row = if v_flip {
                        (nv - 1 - j) as f32
                    } else {
                        j as f32
                    };
                    let pu = r.min.x + (col + 0.5) * r.width() / nu as f32;
                    let pv = r.min.y + (row + 0.5) * r.height() / nv as f32;
                    let want_u = i as f32 * du;
                    let want_v = v_raw(j as f32 * dv, v_flip, phys_h);
                    assert!(
                        (pu - want_u).abs() < 1e-4 && (pv - want_v).abs() < 1e-4,
                        "{plane:?} pixel ({i},{j}): centre ({pu},{pv}) vs overlay ({want_u},{want_v})"
                    );
                }
            }
        }
    }
}
