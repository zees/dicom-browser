// ---------------------------------------------------------------------------
// Slice extraction and registration overlay compositing.
//
// All functions here are pure computation — no egui UI, no structure concerns.
// ---------------------------------------------------------------------------

use egui::Rect;

use crate::model::{Cursor3D, ImageVolume, VolumeGeometry, windowing::hu_slice_to_color_image};

use super::types::Plane;

mod base_swap;
mod dose;
mod params;
mod registration;

pub(super) use dose::{DoseGridMap, composite_dose_wash_pixel, dose_sample, render_dose_layer};
pub(super) use params::{
    BaseOverrideParams, DoseOverlayParams, RegMappingParams, RegOverlayParams,
};

// ── Public slice extraction API ──────────────────────────────────────────────

/// Extract the appropriate 2-D slice from the volume and apply W/L windowing.
///
/// If `reg_overlay` is present the slice is composited blue+amber (registration).
/// The dose wash is not part of this image: it is drawn on top as its own
/// screen-resolution layer (see `dose_layer`), so it stays sharp regardless of
/// the image grid and texture filter.
///
/// Coronal and sagittal images are laid out on the volume's display raster
/// ([`VolumeGeometry::reformat_raster`]): one row per slot on a uniform axis, a
/// fine raster on a non-uniform one, where `interpolate` (the *Image
/// interpolation* setting) decides between repeated and blended slot rows.
#[allow(clippy::too_many_arguments)]
pub(super) fn extract_slice_image(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    wc: f64,
    ww: f64,
    interpolate: bool,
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
        registration::extract_slice_image_overlay(
            vol,
            primary_iop,
            cursor,
            plane,
            wc,
            ww,
            interpolate,
            ov,
        )
    } else if let Some(image) = color_slice_image(vol, cursor, plane, interpolate) {
        // A colour volume shows its acquired colours. W/L does not apply: the
        // pixels are a rendered picture, not measurements.
        image
    } else {
        match plane {
            Plane::Axial => {
                let slice = vol.axial_slice(cursor.axial_index());
                let rows = slice.shape()[0];
                let cols = slice.shape()[1];
                hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
            }
            Plane::Coronal => {
                let slice = vol.coronal_reformat(cursor.coronal_index(), interpolate);
                let rows = slice.shape()[0];
                let cols = slice.shape()[1];
                hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
            }
            Plane::Sagittal => {
                let slice = vol.sagittal_reformat(cursor.sagittal_index(), interpolate);
                let rows = slice.shape()[0];
                let cols = slice.shape()[1];
                hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
            }
        }
    }
}

/// Acquired slice `z` exactly as stored, windowed like the transversal
/// viewport (it *is* that viewport's path, minus overlays and base swap): the
/// series grid's cell image (plan-82).
pub(super) fn native_slice_image(
    vol: &ImageVolume,
    z: usize,
    wc: f64,
    ww: f64,
) -> egui::ColorImage {
    extract_slice_image(
        vol,
        vol.iop_or_identity(),
        Cursor3D::new(0.0, 0.0, z as f32),
        Plane::Axial,
        wc,
        ww,
        false,
        None,
        None,
    )
}

/// The plane's slice of a colour volume, on the same raster as the grayscale
/// one; `None` for a grayscale volume.
fn color_slice_image(
    vol: &ImageVolume,
    cursor: Cursor3D,
    plane: Plane,
    interpolate: bool,
) -> Option<egui::ColorImage> {
    let slice = match plane {
        Plane::Axial => vol.color_axial_slice(cursor.axial_index())?.to_owned(),
        Plane::Coronal => vol.color_coronal_reformat(cursor.coronal_index(), interpolate)?,
        Plane::Sagittal => vol.color_sagittal_reformat(cursor.sagittal_index(), interpolate)?,
    };
    let (rows, cols) = (slice.shape()[0], slice.shape()[1]);
    Some(egui::ColorImage {
        size: [cols, rows],
        source_size: egui::vec2(cols as f32, rows as f32),
        pixels: slice
            .iter()
            .map(|&[r, g, b]| egui::Color32::from_rgb(r, g, b))
            .collect(),
    })
}

/// Maps an output pixel `(row, col)` of a plane's slice image to patient mm:
/// the native slice on the axial plane, the display raster rows on the
/// coronal / sagittal ones.
pub(super) struct ReformatPixels {
    origin: [f32; 3],
    /// Patient-mm step per output column and per output row.
    du: [f32; 3],
    dv: [f32; 3],
    /// Patient mm of output pixel (0, 0).
    p00: [f32; 3],
}

impl ReformatPixels {
    pub(super) fn new(vol: &ImageVolume, iop: [f32; 6], cursor: Cursor3D, plane: Plane) -> Self {
        use super::geometry::{cross3, scale3};
        let geom = &vol.geometry;
        let col_dir = [iop[0], iop[1], iop[2]];
        let row_dir = [iop[3], iop[4], iop[5]];
        let normal = cross3(col_dir, row_dir);
        let (dy, dx) = (geom.row_mm(), geom.col_mm());
        let raster = geom.reformat_raster();
        // (u step, v step, in-plane offset of pixel (0,0) along u/v/normal).
        let (du, dv, [a, b, c]) = match plane {
            Plane::Axial => (
                scale3(col_dir, dx),
                scale3(row_dir, dy),
                [0.0, 0.0, geom.slot_to_mm(cursor.axial_index() as f32)],
            ),
            Plane::Coronal => (
                scale3(col_dir, dx),
                scale3(normal, raster.step_mm),
                [0.0, cursor.coronal_index() as f32 * dy, raster.start_mm],
            ),
            Plane::Sagittal => (
                scale3(row_dir, dy),
                scale3(normal, raster.step_mm),
                [cursor.sagittal_index() as f32 * dx, 0.0, raster.start_mm],
            ),
        };
        // `[a, b, c]` are mm along (col_dir, row_dir, normal); axial stores the
        // through-plane offset in `c`, coronal `b`, sagittal `a`.
        let p00 = std::array::from_fn(|k| a * col_dir[k] + b * row_dir[k] + c * normal[k]);
        Self {
            origin: vol.origin,
            du,
            dv,
            p00,
        }
    }

    #[inline]
    pub(super) fn patient(&self, row: usize, col: usize) -> [f32; 3] {
        let (r, c) = (row as f32, col as f32);
        std::array::from_fn(|k| self.origin[k] + self.p00[k] + c * self.du[k] + r * self.dv[k])
    }
}

/// The acquired slot of `geom` nearest to offset `mm` along its normal, with
/// that slot's own offset — `None` beyond the outer bounds of the stack.
#[inline]
pub(super) fn nearest_acquired_slot(geom: &VolumeGeometry, mm: f32) -> Option<(usize, f32)> {
    let z = geom.slot_containing(mm)?;
    Some((z, geom.slot_to_mm(z as f32)))
}

/// Physical size of a plane's image in mm: `(width_mm, height_mm)`. The
/// height of a coronal / sagittal image is its display raster's
/// ([`VolumeGeometry::reformat_raster`]): `nz · dz` on a uniform axis.
#[inline]
pub(super) fn plane_phys_size(
    plane: Plane,
    ny: usize,
    nx: usize,
    geom: &VolumeGeometry,
) -> (f32, f32) {
    let (dy, dx) = (geom.row_mm(), geom.col_mm());
    match plane {
        Plane::Axial => (nx as f32 * dx, ny as f32 * dy),
        Plane::Coronal => (nx as f32 * dx, geom.reformat_raster().height_mm()),
        Plane::Sagittal => (ny as f32 * dy, geom.reformat_raster().height_mm()),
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
#[inline]
pub(super) fn in_plane_cursor_mm(
    cursor: Cursor3D,
    plane: Plane,
    geom: &VolumeGeometry,
) -> (f32, f32) {
    let (dy, dx) = (geom.row_mm(), geom.col_mm());
    match plane {
        Plane::Axial => (cursor.x * dx, cursor.y * dy),
        Plane::Coronal => (cursor.x * dx, geom.slot_to_mm(cursor.z)),
        Plane::Sagittal => (cursor.y * dy, geom.slot_to_mm(cursor.z)),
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
///
/// Along the slice normal the rows are the display raster's: row `k` centred at
/// `start + k · step` ([`VolumeGeometry::reformat_raster`]; `start = 0`,
/// `step = dz` on a uniform axis).
pub(super) fn slice_image_rect_mm(
    plane: Plane,
    geom: &VolumeGeometry,
    phys_w: f32,
    phys_h: f32,
    v_flip: bool,
) -> Rect {
    let (dy, dx) = (geom.row_mm(), geom.col_mm());
    let raster = geom.reformat_raster();
    let (du, dv, v0) = match plane {
        Plane::Axial => (dx, dy, 0.0),
        Plane::Coronal => (dx, raster.step_mm, raster.start_mm),
        Plane::Sagittal => (dy, raster.step_mm, raster.start_mm),
    };
    let top = if v_flip { 0.5 * dv - v0 } else { v0 - 0.5 * dv };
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
        let geom = VolumeGeometry::uniform(spacing, nz);
        let (dz, dy, dx) = spacing;
        for (plane, du, dv, nu, nv) in [
            (Plane::Axial, dx, dy, nx, ny),
            (Plane::Coronal, dx, dz, nx, nz),
            (Plane::Sagittal, dy, dz, ny, nz),
        ] {
            let v_flip = matches!(plane, Plane::Coronal | Plane::Sagittal);
            let (phys_w, phys_h) = plane_phys_size(plane, ny, nx, &geom);
            let r = slice_image_rect_mm(plane, &geom, phys_w, phys_h, v_flip);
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

    /// On a non-uniform axis the reformat raster row centred at offset `mm`
    /// must land exactly where an overlay draws that offset, and every slot's
    /// band must be centred on the slot's own position.
    #[test]
    fn non_uniform_raster_rows_match_overlay_offsets() {
        let geom =
            VolumeGeometry::from_positions(&[0.0, 5.0, 10.0, 13.0, 16.0, 21.0], 1.0, 1.0).unwrap();
        let raster = geom.reformat_raster();
        for plane in [Plane::Coronal, Plane::Sagittal] {
            for v_flip in [false, true] {
                let (phys_w, phys_h) = plane_phys_size(plane, 4, 4, &geom);
                assert_eq!(phys_h, raster.height_mm());
                let r = slice_image_rect_mm(plane, &geom, phys_w, phys_h, v_flip);
                let nv = raster.rows;
                for k in 0..nv {
                    let row = if v_flip { nv - 1 - k } else { k };
                    let pv = r.min.y + (row as f32 + 0.5) * r.height() / nv as f32;
                    let want = v_raw(raster.row_mm(k), v_flip, phys_h);
                    assert!((pv - want).abs() < 1e-3, "{plane:?} flip {v_flip} row {k}");
                }
            }
        }
        // The image spans exactly the slots' bands: from half the first step
        // below slot 0 to half the last step above the last slot.
        let r = slice_image_rect_mm(Plane::Coronal, &geom, 4.0, raster.height_mm(), false);
        assert!((r.min.y - -2.5).abs() < 1e-4);
        assert!((r.max.y - 23.5).abs() < 1e-4);
    }
}
