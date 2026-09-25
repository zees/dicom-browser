use egui::{Color32, ColorImage};

use super::raw_frame::RawFrame;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Convert a `RawFrame` to an egui `ColorImage` by applying window/level.
pub fn frame_to_color_image(frame: &RawFrame, wc: f64, ww: f64) -> ColorImage {
    match frame {
        RawFrame::Gray {
            bytes,
            rows,
            cols,
            bits_allocated,
            pixel_repr,
            rescale_slope,
            rescale_intercept,
            invert,
            ..
        } => apply_windowing_gray(
            bytes,
            *rows,
            *cols,
            *bits_allocated,
            *pixel_repr,
            *rescale_slope,
            *rescale_intercept,
            *invert,
            wc,
            ww,
        ),
        RawFrame::Rgb { rgba, rows, cols } => {
            ColorImage::from_rgba_unmultiplied([*cols as usize, *rows as usize], rgba)
        }
    }
}

/// Convert a 2-D slice of HU values (already rescaled f32) to a `ColorImage`.
///
/// `slice` is row-major: index `[row * cols + col]`.
pub fn hu_slice_to_color_image(
    slice: &[f32],
    rows: usize,
    cols: usize,
    wc: f64,
    ww: f64,
) -> ColorImage {
    use rayon::prelude::*;

    let lower = wc - ww / 2.0;
    let range = ww.max(1.0);

    let pixels: Vec<Color32> = slice
        .par_iter()
        .map(|&v| gray_pixel(v as f64, lower, range, false))
        .collect();

    ColorImage {
        size: [cols, rows],
        pixels,
        source_size: egui::epaint::vec2(cols as f32, rows as f32),
    }
}

/// Compute window centre/width from the min/max pixel values of a frame.
/// Used as a fallback when the DICOM header contains no Window tags.
pub fn compute_auto_window(frame: &RawFrame) -> (f64, f64) {
    let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);

    match frame {
        RawFrame::Gray {
            bytes,
            bits_allocated,
            pixel_repr,
            rescale_slope: slope,
            rescale_intercept: intercept,
            ..
        } => match (bits_allocated, pixel_repr) {
            (16, 1) => {
                for b in bytes.chunks_exact(2) {
                    let v = i16::from_le_bytes([b[0], b[1]]) as f64 * slope + intercept;
                    if v < min {
                        min = v;
                    }
                    if v > max {
                        max = v;
                    }
                }
            }
            (16, _) => {
                for b in bytes.chunks_exact(2) {
                    let v = u16::from_le_bytes([b[0], b[1]]) as f64 * slope + intercept;
                    if v < min {
                        min = v;
                    }
                    if v > max {
                        max = v;
                    }
                }
            }
            (32, 1) => {
                for b in bytes.chunks_exact(4) {
                    let v =
                        i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 * slope + intercept;
                    min = min.min(v);
                    max = max.max(v);
                }
            }
            (32, _) => {
                for b in bytes.chunks_exact(4) {
                    let v =
                        u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 * slope + intercept;
                    min = min.min(v);
                    max = max.max(v);
                }
            }
            _ => {
                for &b in bytes.iter() {
                    let v = b as f64 * slope + intercept;
                    if v < min {
                        min = v;
                    }
                    if v > max {
                        max = v;
                    }
                }
            }
        },
        RawFrame::Rgb { .. } => return (128.0, 256.0),
    }

    if min.is_infinite() || max.is_infinite() || min >= max {
        return (128.0, 256.0);
    }
    ((min + max) / 2.0, max - min)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn apply_windowing_gray(
    bytes: &[u8],
    rows: u32,
    cols: u32,
    bits_allocated: u16,
    pixel_repr: u16,
    slope: f64,
    intercept: f64,
    invert: bool,
    wc: f64,
    ww: f64,
) -> ColorImage {
    use rayon::prelude::*;

    let lower = wc - ww / 2.0;
    // Only guard against a degenerate width: rescaled data (dose in Gy) can
    // legitimately need a window narrower than 1.
    let range = if ww > 0.0 { ww } else { 1.0 };
    let total = (rows * cols) as usize;

    let pixels: Vec<Color32> = match (bits_allocated, pixel_repr) {
        (16, 1) => bytes
            .chunks_exact(2)
            .take(total)
            .collect::<Vec<_>>()
            .par_iter()
            .map(|b| {
                let raw = i16::from_le_bytes([b[0], b[1]]) as f64;
                gray_pixel(raw * slope + intercept, lower, range, invert)
            })
            .collect(),
        (16, _) => bytes
            .chunks_exact(2)
            .take(total)
            .collect::<Vec<_>>()
            .par_iter()
            .map(|b| {
                let raw = u16::from_le_bytes([b[0], b[1]]) as f64;
                gray_pixel(raw * slope + intercept, lower, range, invert)
            })
            .collect(),
        (32, 1) => bytes
            .chunks_exact(4)
            .take(total)
            .collect::<Vec<_>>()
            .par_iter()
            .map(|b| {
                let raw = i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64;
                gray_pixel(raw * slope + intercept, lower, range, invert)
            })
            .collect(),
        (32, _) => bytes
            .chunks_exact(4)
            .take(total)
            .collect::<Vec<_>>()
            .par_iter()
            .map(|b| {
                let raw = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64;
                gray_pixel(raw * slope + intercept, lower, range, invert)
            })
            .collect(),
        (8, _) => bytes
            .iter()
            .take(total)
            .copied()
            .collect::<Vec<_>>()
            .par_iter()
            .map(|&b| gray_pixel(b as f64 * slope + intercept, lower, range, invert))
            .collect(),
        _ => vec![Color32::from_gray(64); total],
    };

    ColorImage {
        size: [cols as usize, rows as usize],
        pixels,
        source_size: egui::epaint::vec2(cols as f32, rows as f32),
    }
}

#[inline]
pub fn gray_pixel(val: f64, lower: f64, range: f64, invert: bool) -> Color32 {
    let mut norm = ((val - lower) / range).clamp(0.0, 1.0);
    if invert {
        norm = 1.0 - norm;
    }
    Color32::from_gray((norm * 255.0) as u8)
}
