//! Bundle previews, rendered from objects the sweep already has in hand.
//!
//! The discovery sweep's stop tags bound *parsing*, not *transfer*: DIMSE
//! always sends the whole object, and WADO-RS retrieves the whole instance, so
//! a dose grid and a contour payload have already crossed the wire by the time
//! `extract` pulls its handful of scalars out. This module turns that
//! already-paid-for data into a small PNG instead of dropping it on the floor —
//! **no preview here costs a retrieval**, only the milliseconds to colourise a
//! single slice.
//!
//! Two renderers, both producing a `PREVIEW_PX`-bounded RGBA/PNG pair:
//!
//! * [`render_dose_preview`] — the dose slice through the grid's maximum (not
//!   the geometric middle, which is often air), in the same wash palette the
//!   MPR viewer uses, with the paired structure set's ROI outlines over it.
//! * [`render_outline_preview`] — outlines alone, for a bundle that has a
//!   structure set but no dose.
//!
//! The outlines come from [`StructOutlines`], extracted during Phase 1 and held
//! in memory for the length of one sweep. They are deliberately *not* cached:
//! the rendered PNG is what gets stored, so a re-open needs neither.

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use egui::Color32;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use log::debug;

use crate::dicomhelper::read::int_at;
use crate::model::{DoseColorStop, default_dose_stops};

/// Longest edge of a rendered preview. Matches the card's box so a preview is
/// never upscaled on screen.
pub const PREVIEW_PX: u32 = 128;

// Geometry tags, read the same way `extract` reads them.
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_GRID_FRAME_OFFSET_VEC: Tag = Tag(0x3004, 0x000C);
const TAG_DOSE_GRID_SCALING: Tag = Tag(0x3004, 0x000E);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

/// A rendered preview, in both forms it is needed in: PNG for the cache, RGBA
/// for the texture the UI uploads.
pub struct RenderedPreview {
    pub png: Vec<u8>,
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

// ---------------------------------------------------------------------------
// Structure outlines
// ---------------------------------------------------------------------------

/// One ROI's contours, in patient mm, decimated for drawing at preview size.
pub struct RoiOutline {
    pub color: Color32,
    pub contours: Vec<Vec<[f32; 3]>>,
}

/// The drawable outlines of one RTSTRUCT.
///
/// Held in memory only for the length of a sweep — long enough for Phase 2's
/// doses to draw over them. A dose that arrives when its structure set came
/// from the cache (and so was never re-parsed) simply renders without outlines;
/// ↻ Rescan is what puts them back.
#[derive(Default)]
pub struct StructOutlines {
    pub rois: Vec<RoiOutline>,
}

impl StructOutlines {
    pub fn is_empty(&self) -> bool {
        self.rois.is_empty()
    }
}

/// Points closer together than this contribute nothing at 128 px and are
/// dropped: a contour digitised at 0.1 mm carries thousands of points per
/// slice, and holding all of them for every ROI of every structure set is the
/// only part of this that could grow without bound.
const DECIMATE_MM: f32 = 1.0;

/// Extract drawable outlines from a parsed RTSTRUCT.
///
/// Reuses the RTSTRUCT parser the viewers use — a preview must not develop its
/// own opinion about what a contour is.
pub fn outlines_from_rtstruct(obj: &DefaultDicomObject) -> StructOutlines {
    let structures = crate::app::rtstruct_worker::structures_from_rtstruct_standalone(obj);
    let mut rois = Vec::new();
    for st in structures {
        let Some(geom) = st.contour_geometry() else {
            continue;
        };
        let contours: Vec<Vec<[f32; 3]>> = geom
            .contours
            .iter()
            .filter(|c| c.len() >= 3)
            .map(|c| decimate(c, DECIMATE_MM))
            .filter(|c| c.len() >= 3)
            .collect();
        if !contours.is_empty() {
            rois.push(RoiOutline {
                color: st.color,
                contours,
            });
        }
    }
    StructOutlines { rois }
}

/// Drop points closer than `min_mm` to the previously kept one. The first point
/// is always kept, so a contour never loses its anchor.
fn decimate(points: &[[f32; 3]], min_mm: f32) -> Vec<[f32; 3]> {
    let mut out: Vec<[f32; 3]> = Vec::with_capacity(points.len() / 2);
    for p in points {
        match out.last() {
            None => out.push(*p),
            Some(last) => {
                let d = (0..3).map(|k| (p[k] - last[k]).powi(2)).sum::<f32>().sqrt();
                if d >= min_mm {
                    out.push(*p);
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Slice geometry
// ---------------------------------------------------------------------------

/// Where one rendered slice sits in patient space, and how to get from a
/// patient point to a pixel in the rendered image.
///
/// The dose plane is taken as given: the in-plane axes come from
/// ImageOrientationPatient, so an oblique grid maps correctly rather than being
/// assumed axial.
#[derive(Debug, Clone, Copy)]
struct SliceGeometry {
    ipp: [f32; 3],
    /// Direction of increasing column index (IOP's first cosine).
    e_col_dir: [f32; 3],
    /// Direction of increasing row index (IOP's second cosine).
    e_row_dir: [f32; 3],
    normal: [f32; 3],
    /// Spacing between columns (mm) — PixelSpacing[1].
    col_sp: f32,
    /// Spacing between rows (mm) — PixelSpacing[0].
    row_sp: f32,
    cols: u32,
    rows: u32,
    /// Output image size, after aspect correction and downsampling.
    dst_w: u32,
    dst_h: u32,
    /// This slice's offset along the normal from `ipp`.
    offset: f32,
    /// Half-thickness within which a contour counts as "on this slice".
    half_thickness: f32,
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

impl SliceGeometry {
    /// Pixel coordinates of a patient point, or `None` when the point lies off
    /// this slice (further than half a slice thickness along the normal).
    fn patient_to_px(&self, p: [f32; 3]) -> Option<(f32, f32)> {
        let d = [p[0] - self.ipp[0], p[1] - self.ipp[1], p[2] - self.ipp[2]];
        if (dot(d, self.normal) - self.offset).abs() > self.half_thickness {
            return None;
        }
        let x_idx = dot(d, self.e_col_dir) / self.col_sp.max(1e-6);
        let y_idx = dot(d, self.e_row_dir) / self.row_sp.max(1e-6);
        Some((
            x_idx * self.dst_w as f32 / self.cols.max(1) as f32,
            y_idx * self.dst_h as f32 / self.rows.max(1) as f32,
        ))
    }
}

// ---------------------------------------------------------------------------
// Dose preview
// ---------------------------------------------------------------------------

/// Render the dose slice through the grid's maximum, with `outlines` drawn over
/// it when the paired structure set was parsed in this sweep.
///
/// `Err` is a soft outcome: the caller falls back to the card's status box. A
/// compressed (encapsulated) dose grid lands here — the raw layout below cannot
/// read one, exactly as `dose_worker` cannot.
pub fn render_dose_preview(
    obj: &DefaultDicomObject,
    outlines: Option<&StructOutlines>,
) -> Result<RenderedPreview, String> {
    let rows = u32_at(obj, TAG_ROWS).ok_or("missing Rows")?;
    let cols = u32_at(obj, TAG_COLS).ok_or("missing Columns")?;
    let nframes = u32_at(obj, TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1);
    let bits = u32_at(obj, TAG_BITS_ALLOCATED).unwrap_or(32);
    if rows == 0 || cols == 0 {
        return Err("dose grid has a zero dimension".to_owned());
    }

    let (row_sp, col_sp) = pixel_spacing(obj);
    let iop = orientation(obj);
    let e_col_dir = [iop[0], iop[1], iop[2]];
    let e_row_dir = [iop[3], iop[4], iop[5]];
    let normal = cross(e_col_dir, e_row_dir);
    let ipp = position(obj);
    let offsets = frame_offsets(obj);
    let slice_sp = if offsets.len() >= 2 {
        (offsets[1] - offsets[0]).abs().max(0.1)
    } else {
        1.0
    };
    let scaling = obj
        .element_opt(TAG_DOSE_GRID_SCALING)
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(1.0) as f32;

    // ── Pixel data ──────────────────────────────────────────────────────────
    let bytes_per = match bits {
        16 => 2usize,
        32 => 4usize,
        other => return Err(format!("unsupported BitsAllocated for RT Dose: {other}")),
    };
    let px = obj
        .element_opt(TAG_PIXEL_DATA)
        .ok()
        .flatten()
        .ok_or("missing PixelData")?
        .to_bytes()
        .map_err(|e| format!("could not read pixel data: {e}"))?;
    let frame_len = (rows as usize) * (cols as usize);
    let needed = frame_len * nframes as usize * bytes_per;
    if px.len() < needed {
        // Encapsulated (compressed) pixel data lands here too: its length bears
        // no relation to the uncompressed grid.
        return Err(format!(
            "pixel data too short: {} bytes, need {needed}",
            px.len()
        ));
    }

    let (best_frame, max_raw) = max_frame(&px, nframes as usize, frame_len, bytes_per);
    let max_gy = max_raw * scaling;
    if max_gy <= 0.0 {
        return Err("dose grid is empty".to_owned());
    }

    // ── The chosen slice, downsampled in dose units ─────────────────────────
    //
    // Averaging Gy and colourising afterwards; colourising first and averaging
    // the colours would blend across palette bands and invent values that are
    // in no isodose.
    let base = best_frame * frame_len * bytes_per;
    let slice: Vec<f32> = (0..frame_len)
        .map(|i| raw_at(&px, base + i * bytes_per, bytes_per) * scaling)
        .collect();

    let (dst_w, dst_h) = crate::app::series_overview::thumb::target_size(
        cols,
        rows,
        (row_sp / col_sp.max(1e-6)).clamp(0.1, 10.0),
        PREVIEW_PX,
    );
    let small = box_downsample_f32(&slice, cols, rows, dst_w, dst_h);

    let stops = default_dose_stops(max_gy);
    let mut rgba: Vec<u8> = Vec::with_capacity((dst_w * dst_h * 4) as usize);
    for v in &small {
        let c = wash_color(*v, &stops, max_gy);
        rgba.extend_from_slice(&[c[0], c[1], c[2], c[3]]);
    }

    // ── Outlines over the wash ──────────────────────────────────────────────
    if let Some(outlines) = outlines.filter(|o| !o.is_empty()) {
        let geom = SliceGeometry {
            ipp,
            e_col_dir,
            e_row_dir,
            normal,
            col_sp,
            row_sp,
            cols,
            rows,
            dst_w,
            dst_h,
            offset: offsets.get(best_frame).copied().unwrap_or(0.0),
            half_thickness: slice_sp / 2.0,
        };
        draw_outlines(&mut rgba, dst_w, dst_h, outlines, &geom);
    }

    encode(rgba, dst_w, dst_h)
}

/// Render a card preview from a dose Parametric Map (plan-73): the frame
/// holding the maximum, as a dose wash. Decoded by the viewer's own decoder
/// (float pixels, functional-group geometry, Real World Value Mapping). The
/// baseline's structures are SEGs, so no outlines are drawn over it yet.
pub fn render_dose_pm_preview(obj: &DefaultDicomObject) -> Result<RenderedPreview, String> {
    let (decoded, _) = crate::app::dose_worker::decode_dose_pm_object(obj)?;
    if decoded.max_gy <= 0.0 {
        return Err("dose grid is empty".to_owned());
    }
    let data = &decoded.volume.data;
    let (nz, ny, nx) = data.dim();
    if nz == 0 || ny == 0 || nx == 0 {
        return Err("dose grid has a zero dimension".to_owned());
    }
    let best = (0..nz)
        .max_by(|&a, &b| {
            let m = |k: usize| {
                data.index_axis(ndarray::Axis(0), k)
                    .fold(0.0_f32, |m, &v| m.max(v))
            };
            m(a).total_cmp(&m(b))
        })
        .unwrap_or(0);
    let slice: Vec<f32> = data
        .index_axis(ndarray::Axis(0), best)
        .iter()
        .copied()
        .collect();
    let (row_sp, col_sp) = (
        decoded.volume.geometry.row_mm(),
        decoded.volume.geometry.col_mm(),
    );
    let (cols, rows) = (nx as u32, ny as u32);
    let (dst_w, dst_h) = crate::app::series_overview::thumb::target_size(
        cols,
        rows,
        (row_sp / col_sp.max(1e-6)).clamp(0.1, 10.0),
        PREVIEW_PX,
    );
    let small = box_downsample_f32(&slice, cols, rows, dst_w, dst_h);
    let stops = default_dose_stops(decoded.max_gy);
    let mut rgba: Vec<u8> = Vec::with_capacity((dst_w * dst_h * 4) as usize);
    for v in &small {
        rgba.extend_from_slice(&wash_color(*v, &stops, decoded.max_gy));
    }
    encode(rgba, dst_w, dst_h)
}

/// Index of the frame holding the largest raw value, and that value.
///
/// The maximum is where the plan is aimed. The geometric middle frame — the
/// rule the series thumbnails use — is often air or a build-up region, which
/// makes for a preview that says nothing.
fn max_frame(px: &[u8], nframes: usize, frame_len: usize, bytes_per: usize) -> (usize, f32) {
    let mut best = (0usize, 0.0f32);
    for f in 0..nframes {
        let base = f * frame_len * bytes_per;
        let mut frame_max = 0.0f32;
        for i in 0..frame_len {
            let v = raw_at(px, base + i * bytes_per, bytes_per);
            if v > frame_max {
                frame_max = v;
            }
        }
        if frame_max > best.1 {
            best = (f, frame_max);
        }
    }
    best
}

fn raw_at(px: &[u8], off: usize, bytes_per: usize) -> f32 {
    match bytes_per {
        2 => u16::from_le_bytes([px[off], px[off + 1]]) as f32,
        _ => u32::from_le_bytes([px[off], px[off + 1], px[off + 2], px[off + 3]]) as f32,
    }
}

/// The colour of one dose value in the standard wash palette.
///
/// Below the lowest stop the pixel is transparent-to-black: a preview that
/// painted the whole grid would be a rectangle of colour with no shape to it.
/// Alpha ramps in over the lowest stop so the low-dose bath has a soft edge.
fn wash_color(gy: f32, stops: &[DoseColorStop], max_gy: f32) -> [u8; 4] {
    let Some(first) = stops.first() else {
        return [0, 0, 0, 255];
    };
    if gy <= 0.0 || max_gy <= 0.0 {
        return [0, 0, 0, 255];
    }
    if gy < first.dose_gy {
        // Fade the sub-threshold bath into the black ground rather than cutting
        // it off at a hard isodose edge.
        let t = (gy / first.dose_gy).clamp(0.0, 1.0);
        let c = first.color;
        return blend_on_black(c, (t * t * 200.0) as u8);
    }
    for w in stops.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if gy <= b.dose_gy {
            let span = (b.dose_gy - a.dose_gy).max(1e-6);
            let t = ((gy - a.dose_gy) / span).clamp(0.0, 1.0);
            let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
            return [
                lerp(a.color.r(), b.color.r()),
                lerp(a.color.g(), b.color.g()),
                lerp(a.color.b(), b.color.b()),
                255,
            ];
        }
    }
    let last = stops[stops.len() - 1].color;
    [last.r(), last.g(), last.b(), 255]
}

/// Composite `c` at `alpha` over black, so the PNG stays fully opaque and the
/// card needs no blending of its own.
fn blend_on_black(c: Color32, alpha: u8) -> [u8; 4] {
    let a = alpha as f32 / 255.0;
    [
        (c.r() as f32 * a) as u8,
        (c.g() as f32 * a) as u8,
        (c.b() as f32 * a) as u8,
        255,
    ]
}

// ---------------------------------------------------------------------------
// Outline-only preview
// ---------------------------------------------------------------------------

/// Render outlines alone, for a bundle whose structure set has no dose.
///
/// The plane is the one carrying the most contour points — the slice through
/// the bulk of the anatomy — and the field of view is the outlines' own bounding
/// box, so the ROIs fill the preview whatever their absolute position.
pub fn render_outline_preview(outlines: &StructOutlines) -> Option<RenderedPreview> {
    if outlines.is_empty() {
        return None;
    }
    // Contours are stored per slice, so grouping by z (to 0.1 mm) finds the
    // busiest plane without assuming a slice thickness.
    let mut by_z: std::collections::HashMap<i32, usize> = std::collections::HashMap::new();
    for roi in &outlines.rois {
        for c in &roi.contours {
            if let Some(p) = c.first() {
                *by_z.entry((p[2] * 10.0).round() as i32).or_default() += c.len();
            }
        }
    }
    let (z_key, _) = by_z.into_iter().max_by_key(|&(_, n)| n)?;
    let z = z_key as f32 / 10.0;

    // Bounding box of everything on that plane.
    let on_plane = |c: &Vec<[f32; 3]>| c.first().is_some_and(|p| (p[2] - z).abs() < 0.05);
    let (mut min_x, mut min_y) = (f32::MAX, f32::MAX);
    let (mut max_x, mut max_y) = (f32::MIN, f32::MIN);
    for roi in &outlines.rois {
        for c in roi.contours.iter().filter(|c| on_plane(c)) {
            for p in c {
                min_x = min_x.min(p[0]);
                max_x = max_x.max(p[0]);
                min_y = min_y.min(p[1]);
                max_y = max_y.max(p[1]);
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return None;
    }
    // 5% margin so nothing is drawn hard against the edge.
    let (w_mm, h_mm) = (
        (max_x - min_x).max(1.0) * 1.1,
        (max_y - min_y).max(1.0) * 1.1,
    );
    let (cx, cy) = ((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
    let scale = (PREVIEW_PX as f32 / w_mm).min(PREVIEW_PX as f32 / h_mm);
    let dst_w = ((w_mm * scale).round() as u32).clamp(1, PREVIEW_PX);
    let dst_h = ((h_mm * scale).round() as u32).clamp(1, PREVIEW_PX);

    let geom = SliceGeometry {
        ipp: [cx - w_mm / 2.0, cy - h_mm / 2.0, z],
        e_col_dir: [1.0, 0.0, 0.0],
        e_row_dir: [0.0, 1.0, 0.0],
        normal: [0.0, 0.0, 1.0],
        col_sp: w_mm / dst_w.max(1) as f32,
        row_sp: h_mm / dst_h.max(1) as f32,
        cols: dst_w,
        rows: dst_h,
        dst_w,
        dst_h,
        offset: 0.0,
        half_thickness: 0.05,
    };

    let mut rgba = vec![0u8; (dst_w * dst_h * 4) as usize];
    for px in rgba.chunks_exact_mut(4) {
        px[3] = 255;
    }
    draw_outlines(&mut rgba, dst_w, dst_h, outlines, &geom);
    encode(rgba, dst_w, dst_h).ok()
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

fn draw_outlines(rgba: &mut [u8], w: u32, h: u32, outlines: &StructOutlines, geom: &SliceGeometry) {
    for roi in &outlines.rois {
        for contour in &roi.contours {
            let pts: Vec<(f32, f32)> = contour
                .iter()
                .filter_map(|p| geom.patient_to_px(*p))
                .collect();
            // A contour is only drawn when *every* point projected: a partial
            // one would draw a chord across the ROI that is not its boundary.
            if pts.len() < 3 || pts.len() != contour.len() {
                continue;
            }
            for pair in pts.windows(2) {
                draw_line(rgba, w, h, pair[0], pair[1], roi.color);
            }
            // Contours are closed; DICOM does not repeat the first point.
            draw_line(rgba, w, h, pts[pts.len() - 1], pts[0], roi.color);
        }
    }
}

/// A 1-px line, DDA. No anti-aliasing: at 128 px an aliased outline reads more
/// clearly than a smeared one.
fn draw_line(rgba: &mut [u8], w: u32, h: u32, a: (f32, f32), b: (f32, f32), color: Color32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0);
    if !steps.is_finite() || steps > 4096.0 {
        return;
    }
    for i in 0..=(steps as i32) {
        let t = i as f32 / steps;
        let x = (a.0 + dx * t).round();
        let y = (a.1 + dy * t).round();
        if x < 0.0 || y < 0.0 || x >= w as f32 || y >= h as f32 {
            continue;
        }
        let o = ((y as u32 * w + x as u32) * 4) as usize;
        rgba[o] = color.r();
        rgba[o + 1] = color.g();
        rgba[o + 2] = color.b();
        rgba[o + 3] = 255;
    }
}

/// Average the source values falling into each destination pixel — the f32
/// counterpart of the thumbnail renderer's box filter.
fn box_downsample_f32(src: &[f32], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<f32> {
    let mut out = vec![0.0f32; (dst_w * dst_h) as usize];
    for dy in 0..dst_h {
        let y0 = (dy as u64 * src_h as u64 / dst_h as u64) as u32;
        let y1 = (((dy + 1) as u64 * src_h as u64 / dst_h as u64) as u32).max(y0 + 1);
        for dx in 0..dst_w {
            let x0 = (dx as u64 * src_w as u64 / dst_w as u64) as u32;
            let x1 = (((dx + 1) as u64 * src_w as u64 / dst_w as u64) as u32).max(x0 + 1);
            let (mut acc, mut n) = (0.0f32, 0u32);
            for y in y0..y1.min(src_h) {
                for x in x0..x1.min(src_w) {
                    acc += src[(y * src_w + x) as usize];
                    n += 1;
                }
            }
            out[(dy * dst_w + dx) as usize] = acc / n.max(1) as f32;
        }
    }
    out
}

fn encode(rgba: Vec<u8>, w: u32, h: u32) -> Result<RenderedPreview, String> {
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Best, FilterType::Adaptive)
        .write_image(&rgba, w, h, ExtendedColorType::Rgba8)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    debug!(
        "[rt_bundle_worker] preview rendered {w}x{h}, {} B",
        png.len()
    );
    Ok(RenderedPreview { png, rgba, w, h })
}

// ---------------------------------------------------------------------------
// Small header readers
// ---------------------------------------------------------------------------

/// A non-negative header count (Rows, Columns, …).
fn u32_at(obj: &DefaultDicomObject, tag: Tag) -> Option<u32> {
    int_at(obj, tag).and_then(|v| u32::try_from(v).ok())
}

/// Every DS value that parses, with the bad ones *skipped* — unlike
/// `dicomhelper::read::floats_at`, which fails the whole list. A skipped
/// value shifts the ones after it; kept as it was (plan-77 §7, phase 4).
fn ds_values_skipping_bad(obj: &DefaultDicomObject, tag: Tag) -> Vec<f32> {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .map(|v| {
            v.iter()
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn pixel_spacing(obj: &DefaultDicomObject) -> (f32, f32) {
    let v = ds_values_skipping_bad(obj, TAG_PIXEL_SPACING);
    match (v.first(), v.get(1)) {
        (Some(&r), Some(&c)) if r > 0.0 && c > 0.0 => (r, c),
        _ => (1.0, 1.0),
    }
}

fn orientation(obj: &DefaultDicomObject) -> [f32; 6] {
    let v = ds_values_skipping_bad(obj, TAG_IMAGE_ORIENTATION);
    if v.len() >= 6 {
        [v[0], v[1], v[2], v[3], v[4], v[5]]
    } else {
        [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
    }
}

fn position(obj: &DefaultDicomObject) -> [f32; 3] {
    let v = ds_values_skipping_bad(obj, TAG_IMAGE_POSITION);
    if v.len() >= 3 {
        [v[0], v[1], v[2]]
    } else {
        [0.0, 0.0, 0.0]
    }
}

fn frame_offsets(obj: &DefaultDicomObject) -> Vec<f32> {
    ds_values_skipping_bad(obj, TAG_GRID_FRAME_OFFSET_VEC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geom() -> SliceGeometry {
        SliceGeometry {
            ipp: [0.0, 0.0, 0.0],
            e_col_dir: [1.0, 0.0, 0.0],
            e_row_dir: [0.0, 1.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            col_sp: 2.0,
            row_sp: 2.0,
            cols: 100,
            rows: 100,
            dst_w: 50,
            dst_h: 50,
            offset: 10.0,
            half_thickness: 1.5,
        }
    }

    #[test]
    fn a_patient_point_maps_through_spacing_and_downsampling() {
        // 20 mm along the row direction = index 10 of 100 columns = px 5 of 50.
        let p = geom().patient_to_px([20.0, 40.0, 10.0]).expect("on slice");
        assert!((p.0 - 5.0).abs() < 1e-3, "{p:?}");
        assert!((p.1 - 10.0).abs() < 1e-3, "{p:?}");
    }

    #[test]
    fn points_off_the_slice_are_rejected() {
        let g = geom();
        assert!(g.patient_to_px([0.0, 0.0, 10.0]).is_some(), "on plane");
        assert!(g.patient_to_px([0.0, 0.0, 11.0]).is_some(), "within half");
        assert!(g.patient_to_px([0.0, 0.0, 20.0]).is_none(), "far off plane");
    }

    #[test]
    fn an_oblique_plane_maps_along_its_own_axes() {
        // A coronal grid: rows run along +z, columns along +x.
        let g = SliceGeometry {
            e_col_dir: [1.0, 0.0, 0.0],
            e_row_dir: [0.0, 0.0, 1.0],
            normal: [0.0, -1.0, 0.0],
            offset: 0.0,
            ..geom()
        };
        // 20 mm in +z is 10 row indices down, which the 100→50 downsample puts
        // at 5 px — and it is on-plane, not off it.
        let p = g.patient_to_px([0.0, 0.0, 20.0]).expect("on slice");
        assert!((p.1 - 5.0).abs() < 1e-3, "{p:?}");
        assert!((p.0 - 0.0).abs() < 1e-3, "{p:?}");
    }

    #[test]
    fn the_frame_with_the_maximum_wins_not_the_middle_one() {
        // Three 2x2 frames of u16; the last one holds the peak.
        let frames: [[u16; 4]; 3] = [[1, 2, 3, 4], [5, 5, 5, 5], [9, 0, 0, 0]];
        let px: Vec<u8> = frames
            .iter()
            .flat_map(|f| f.iter().flat_map(|v| v.to_le_bytes()))
            .collect();
        assert_eq!(max_frame(&px, 3, 4, 2), (2, 9.0));
    }

    #[test]
    fn an_all_zero_grid_reports_no_maximum() {
        let px = vec![0u8; 3 * 4 * 2];
        assert_eq!(max_frame(&px, 3, 4, 2), (0, 0.0));
    }

    #[test]
    fn the_wash_fades_below_the_lowest_isodose_and_saturates_above_the_top() {
        let stops = default_dose_stops(60.0);
        // Zero is the black ground.
        assert_eq!(wash_color(0.0, &stops, 60.0), [0, 0, 0, 255]);
        // Just under the 10% stop: dark, but on its way to the first colour.
        let low = wash_color(5.0, &stops, 60.0);
        assert!(low[2] > 0 && low[2] < 139, "{low:?}");
        // Above the top stop it clamps to dark red rather than wrapping.
        assert_eq!(wash_color(120.0, &stops, 60.0), [139, 0, 0, 255]);
        // Every pixel is opaque: the card does no blending of its own.
        assert_eq!(wash_color(30.0, &stops, 60.0)[3], 255);
    }

    #[test]
    fn decimation_keeps_the_shape_and_drops_the_noise() {
        // 100 points 0.1 mm apart along x: at 1 mm only every tenth survives.
        let dense: Vec<[f32; 3]> = (0..100).map(|i| [i as f32 * 0.1, 0.0, 0.0]).collect();
        let thin = decimate(&dense, 1.0);
        assert!(thin.len() >= 9 && thin.len() <= 11, "{}", thin.len());
        assert_eq!(thin[0], [0.0, 0.0, 0.0], "the anchor is always kept");
    }

    #[test]
    fn a_line_stays_inside_the_image() {
        let (w, h) = (8u32, 8u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        // Deliberately out of bounds at both ends.
        draw_line(
            &mut rgba,
            w,
            h,
            (-20.0, 4.0),
            (40.0, 4.0),
            Color32::from_rgb(255, 0, 0),
        );
        // Row 4 is painted, row 0 is not, and nothing panicked.
        assert_eq!(rgba[((4 * w + 3) * 4) as usize], 255);
        assert_eq!(rgba[(3 * 4) as usize], 0, "row 0 is untouched");
    }

    #[test]
    fn downsampling_averages_dose_rather_than_point_sampling() {
        // 2x2 Gy values; the single output voxel must be their mean.
        let out = box_downsample_f32(&[10.0, 0.0, 0.0, 0.0], 2, 2, 1, 1);
        assert_eq!(out, vec![2.5]);
    }
}
