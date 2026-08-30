//! DICOM pixel data → [`RawFrame`] conversion, shared by the series viewer and
//! the Series Overview thumbnail renderer.
//!
//! Both need the same photometric rules — YBR→RGB conversion and MONOCHROME1
//! inversion — and the same rescale/window attributes. They live here rather
//! than in each worker so a fix to one cannot silently leave the other behind.
//! `model` deliberately carries no DICOM dependency, which is why this sits in
//! the app layer next to its callers.

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use dicom_pixeldata::DecodedPixelData;

use crate::model::RawFrame;

const TAG_WINDOW_CENTER: Tag = Tag(0x0028, 0x1050);
const TAG_WINDOW_WIDTH: Tag = Tag(0x0028, 0x1051);
const TAG_RESCALE_INTERCEPT: Tag = Tag(0x0028, 0x1052);
const TAG_RESCALE_SLOPE: Tag = Tag(0x0028, 0x1053);

/// WindowCenter/WindowWidth from the header, when both are present and the
/// width is usable. `None` asks the caller to fall back to
/// [`crate::model::compute_auto_window`].
pub(super) fn window_from_header(obj: &DefaultDicomObject) -> Option<(f64, f64)> {
    let f = |tag| {
        obj.element_opt(tag)
            .ok()
            .flatten()
            .and_then(|e| e.to_float64().ok())
    };
    match (f(TAG_WINDOW_CENTER), f(TAG_WINDOW_WIDTH)) {
        (Some(c), Some(w)) if w > 0.0 => Some((c, w)),
        _ => None,
    }
}

/// RescaleSlope/RescaleIntercept, defaulting to the identity transform.
pub(super) fn rescale_from_header(obj: &DefaultDicomObject) -> (f64, f64) {
    let f = |tag, default| {
        obj.element_opt(tag)
            .ok()
            .flatten()
            .and_then(|e| e.to_float64().ok())
            .unwrap_or(default)
    };
    (f(TAG_RESCALE_SLOPE, 1.0), f(TAG_RESCALE_INTERCEPT, 0.0))
}

/// Convert one frame of already-decoded pixel data into a [`RawFrame`].
///
/// Geometry fields (`image_position`, `image_orientation`, `pixel_spacing_mm`)
/// are left `None` — a caller that needs them stamps them from the instance's
/// tags afterwards, as a series is not guaranteed to be geometrically
/// homogeneous.
///
/// `frame_idx` indexes into `decoded`. When the object was decoded with
/// `decode_pixel_data_frame(n)`, `decoded` holds that single frame and the
/// index to pass here is 0.
pub(super) fn raw_frame_from_decoded(
    decoded: &DecodedPixelData,
    frame_idx: u32,
    slope: f64,
    intercept: f64,
) -> Result<RawFrame, String> {
    let rows = decoded.rows();
    let cols = decoded.columns();
    let bits = decoded.bits_allocated();
    let repr = decoded.pixel_representation() as u16;
    let photometric = decoded.photometric_interpretation().to_string();
    let invert = photometric.contains("MONOCHROME1");

    let raw = decoded
        .frame_data(frame_idx)
        .map_err(|e| format!("Frame {frame_idx} decode error: {e}"))?
        .to_vec();

    if photometric.contains("RGB") || photometric.contains("YBR") {
        let rgba: Vec<u8> = if bits == 8 {
            raw.chunks(3)
                .flat_map(|px| {
                    let (r, g, b) = if px.len() >= 3 {
                        (px[0], px[1], px[2])
                    } else {
                        (0, 0, 0)
                    };
                    if photometric.contains("YBR") {
                        let y = px[0] as f32;
                        let cb = px[1] as f32 - 128.0;
                        let cr = px[2] as f32 - 128.0;
                        let r = (y + 1.402 * cr).clamp(0.0, 255.0) as u8;
                        let g = (y - 0.344_136 * cb - 0.714_136 * cr).clamp(0.0, 255.0) as u8;
                        let b = (y + 1.772 * cb).clamp(0.0, 255.0) as u8;
                        [r, g, b, 255u8]
                    } else {
                        [r, g, b, 255u8]
                    }
                })
                .collect()
        } else {
            vec![128u8; (rows * cols * 4) as usize]
        };
        Ok(RawFrame::Rgb { rgba, rows, cols })
    } else {
        Ok(RawFrame::Gray {
            bytes: raw,
            rows,
            cols,
            bits_allocated: bits,
            pixel_repr: repr,
            rescale_slope: slope,
            rescale_intercept: intercept,
            invert,
            image_position: None,
            image_orientation: None,
            pixel_spacing_mm: None,
        })
    }
}
