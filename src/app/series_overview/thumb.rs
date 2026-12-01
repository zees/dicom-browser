//! Turning one DICOM instance into a small PNG thumbnail.
//!
//! Deliberately narrow: decode a *single* frame (never the whole multi-frame
//! object), window it with the same rules the series viewer uses, box-downsample
//! to a small square-ish image, and encode PNG.
//!
//! Any change to what this produces must bump
//! [`crate::preview_cache::THUMB_GEN`], or stale thumbnails rendered by the old
//! code will keep being served from the cache.

use dicom_object::DefaultDicomObject;
use dicom_pixeldata::PixelDecoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use log::debug;

use crate::app::frame_decode::{raw_frame_from_decoded, rescale_from_header, window_from_header};
use crate::model::{ThumbImage, compute_auto_window};
use dicom_dictionary_std::tags;

/// A rendered thumbnail, in both forms it is needed in: PNG for the cache,
/// RGBA for the texture the UI uploads. Encoding once and decoding again to
/// display the very thumbnail we just made would be wasted work.
pub struct RenderedThumb {
    pub png: Vec<u8>,
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// Which frame of the instance was used.
    pub frame: u32,
}

/// Render a thumbnail from one instance.
///
/// `max_px` bounds the longest edge; the aspect ratio of the source (corrected
/// for non-square pixels via PixelSpacing) is preserved.
pub fn render_thumbnail(obj: &DefaultDicomObject, max_px: u32) -> Result<RenderedThumb, String> {
    // Pick the middle frame of a multi-frame object — the same "middle of the
    // data" rule the series-level instance choice uses.
    let n_frames = obj
        .element_opt(tags::NUMBER_OF_FRAMES)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let mid = n_frames / 2;

    // Decode only that frame. `decode_pixel_data()` would decode all of them —
    // ruinous for a 600-frame cine when we need one image.
    let decoded = obj
        .decode_pixel_data_frame(mid)
        .map_err(|e| format!("could not decode frame {mid}: {e}"))?;

    let (slope, intercept) = rescale_from_header(obj);
    // The single-frame decode yields an object holding just that frame.
    let frame = raw_frame_from_decoded(&decoded, 0, slope, intercept)?;

    let (wc, ww) = window_from_header(obj).unwrap_or_else(|| compute_auto_window(&frame));

    let aspect = obj
        .element_opt(tags::PIXEL_SPACING)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let r = v.first()?.trim().parse::<f32>().ok()?;
            let c = v.get(1)?.trim().parse::<f32>().ok()?;
            (r > 0.0 && c > 0.0).then_some(r / c)
        })
        .unwrap_or(1.0);

    let rgba = crate::model::frame_to_color_image(&frame, wc, ww);
    let (src_w, src_h) = (rgba.size[0] as u32, rgba.size[1] as u32);
    if src_w == 0 || src_h == 0 {
        return Err("instance has zero-sized pixel data".to_owned());
    }
    let src: Vec<[u8; 4]> = rgba.pixels.iter().map(|p| p.to_array()).collect();

    let (dst_w, dst_h) = target_size(src_w, src_h, aspect, max_px);
    let scaled = box_downsample(&src, src_w, src_h, dst_w, dst_h);

    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Best, FilterType::Adaptive)
        .write_image(&scaled, dst_w, dst_h, ExtendedColorType::Rgba8)
        .map_err(|e| format!("PNG encode failed: {e}"))?;

    Ok(RenderedThumb {
        png,
        rgba: scaled,
        w: dst_w,
        h: dst_h,
        frame: mid,
    })
}

/// Decode a cached PNG back into the RGBA a texture needs.
///
/// Called on a worker thread, never while laying out a frame: the UI thread
/// must not decode images.
pub fn decode_cached_png(png: &[u8], w: u32, h: u32) -> Result<ThumbImage, String> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| format!("cached thumbnail is unreadable: {e}"))?
        .to_rgba8();
    let (dw, dh) = (img.width(), img.height());
    if dw != w || dh != h {
        // Trust the pixels over the recorded size; a mismatch only means an
        // older row recorded the dimensions differently.
        debug!("[series_overview] cached thumb size {dw}x{dh} != recorded {w}x{h}");
    }
    Ok(ThumbImage {
        rgba: img.into_raw(),
        w: dw,
        h: dh,
    })
}

/// Target size for a source image, preserving aspect (including a non-square
/// pixel aspect) and never upscaling beyond the source.
///
/// Shared with the RT bundle preview renderer so a dose slice and a series
/// thumbnail are fitted to the card by the same rule.
pub(in crate::app) fn target_size(
    src_w: u32,
    src_h: u32,
    pixel_aspect: f32,
    max_px: u32,
) -> (u32, u32) {
    // `pixel_aspect` is row spacing / column spacing: >1 means each row covers
    // more millimetres than each column, so the image is physically taller.
    let phys_w = src_w as f32;
    let phys_h = src_h as f32 * pixel_aspect.clamp(0.1, 10.0);
    let scale = (max_px as f32 / phys_w.max(phys_h)).min(1.0);
    let w = ((phys_w * scale).round() as u32).max(1);
    let h = ((phys_h * scale).round() as u32).max(1);
    (w, h)
}

/// Average the source pixels falling into each destination pixel.
///
/// A box filter rather than nearest-neighbour: at these reduction factors
/// (typically 512 → 128) point sampling drops most of the image and turns fine
/// anatomy into aliasing noise.
fn box_downsample(src: &[[u8; 4]], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for dy in 0..dst_h {
        let y0 = (dy as u64 * src_h as u64 / dst_h as u64) as u32;
        let y1 = (((dy + 1) as u64 * src_h as u64 / dst_h as u64) as u32).max(y0 + 1);
        for dx in 0..dst_w {
            let x0 = (dx as u64 * src_w as u64 / dst_w as u64) as u32;
            let x1 = (((dx + 1) as u64 * src_w as u64 / dst_w as u64) as u32).max(x0 + 1);
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for y in y0..y1.min(src_h) {
                for x in x0..x1.min(src_w) {
                    let p = src[(y * src_w + x) as usize];
                    for c in 0..4 {
                        acc[c] += p[c] as u64;
                    }
                    n += 1;
                }
            }
            let n = n.max(1);
            let o = ((dy * dst_w + dx) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / n) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray_ramp(w: u32, h: u32) -> Vec<[u8; 4]> {
        (0..w * h)
            .map(|i| {
                let v = (i % 256) as u8;
                [v, v, v, 255]
            })
            .collect()
    }

    #[test]
    fn target_size_preserves_aspect_and_caps_longest_edge() {
        assert_eq!(target_size(512, 512, 1.0, 128), (128, 128));
        assert_eq!(target_size(1024, 512, 1.0, 128), (128, 64));
        assert_eq!(target_size(512, 1024, 1.0, 128), (64, 128));
    }

    #[test]
    fn target_size_never_upscales() {
        // A 64x64 source stays 64x64 rather than being blown up to 128.
        assert_eq!(target_size(64, 64, 1.0, 128), (64, 64));
    }

    #[test]
    fn target_size_corrects_non_square_pixels() {
        // Rows twice as tall as columns are wide: a square pixel grid is
        // physically twice as tall as it is wide.
        assert_eq!(target_size(256, 256, 2.0, 128), (64, 128));
    }

    #[test]
    fn downsample_averages_rather_than_point_samples() {
        // 2x2 source, one white pixel: the single output pixel must be the
        // mean (64), not whichever corner a point sample happened to hit.
        let src = vec![
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            [0, 0, 0, 255],
            [0, 0, 0, 255],
        ];
        let out = box_downsample(&src, 2, 2, 1, 1);
        assert_eq!(out[0], 63);
        assert_eq!(out[3], 255, "alpha must be preserved");
    }

    #[test]
    fn downsample_produces_the_requested_dimensions() {
        let src = gray_ramp(97, 61);
        let out = box_downsample(&src, 97, 61, 33, 21);
        assert_eq!(out.len(), 33 * 21 * 4);
    }

    #[test]
    fn downsample_handles_identity_size() {
        let src = gray_ramp(4, 4);
        let out = box_downsample(&src, 4, 4, 4, 4);
        for (i, px) in src.iter().enumerate() {
            assert_eq!(&out[i * 4..i * 4 + 4], px.as_slice());
        }
    }
}
