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

pub(super) use dose::{composite_dose_wash_pixel, dose_sample_trilinear, render_dose_layer};
pub(super) use params::{
    BaseOverrideParams, DoseOverlayParams, DoseSamplingMode, RegOverlayParams,
};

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
