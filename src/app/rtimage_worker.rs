//! Loads the plan-referenced RT Images (DRRs) the MLC pane draws behind the
//! ROI shadows (plan-53).
//!
//! Lazy: nothing here runs until the pane is in ROI mode on a beam that has
//! referenced images, and then only for that beam's images. Each image is
//! retrieved whole, frame 1 decoded, and its geometry read. A failure is
//! reported per image and stays an overlay note — it never becomes the
//! viewer's error, so the bundle remains usable.

use super::spawn::{WorkerCtx, spawn_stream};
use crate::app::types::TabId;
use std::sync::Arc;

use dicom_object::DefaultDicomObject;
use dicom_pixeldata::PixelDecoder;
use log::{debug, warn};

use crate::backend::DicomBackend;
use crate::dicomhelper::rt::image::parse_rt_image_header;
use crate::model::{BundleRtImage, RawFrame, RtImage2d};

use super::types::TaskResult;
use dicom_dictionary_std::tags;

impl super::DicomBrowserApp {
    /// Start loading the RT Images the MLC pane of `tab_id` asked for, from
    /// the archive its bundle came from (the active browser's when that
    /// Patient Overview is gone).
    pub(super) fn start_rt_image_loads(&mut self, tab_id: TabId, images: Vec<BundleRtImage>) {
        let backend = self
            .bundle_backend(tab_id)
            .or_else(|| self.browser().backend.as_ref().map(Arc::clone));
        let Some(backend) = backend else {
            // Each image fails on its own; the bundle stays usable.
            for img in images {
                self.on_rt_image_loaded(tab_id, img.sop_uid, Err("no archive connected".into()));
            }
            return;
        };
        load_rt_images(backend, images, tab_id, self.worker());
    }

    pub(super) fn on_rt_image_loaded(
        &mut self,
        tab_id: TabId,
        sop_uid: String,
        result: Result<RtImage2d, String>,
    ) {
        if let Some(tab) = self.tab_by_id_mut(tab_id)
            && let super::types::TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.apply_rt_image_loaded(&sop_uid, result);
        }
    }
}

/// Retrieve and decode `images` one after another on a worker thread, sending
/// `RtImageReady` / `RtImageFailed` for each.
pub(super) fn load_rt_images(
    backend: Arc<dyn DicomBackend>,
    images: Vec<BundleRtImage>,
    tab_id: TabId,
    wctx: WorkerCtx,
) {
    spawn_stream("rt-images", wctx, move |wctx| {
        for img in images {
            let result = backend
                .get_object(&(&img).into())
                .map_err(|e| e.to_string())
                .and_then(|obj| rt_image_from_object(&img.sop_uid, &obj));
            let msg = match result {
                Ok(image) => {
                    debug!(
                        "[rtimage_worker] {} loaded: {}×{}, gantry {:?}",
                        img.sop_uid, image.cols, image.rows, image.header.gantry_angle_deg
                    );
                    TaskResult::RtImageReady {
                        tab_id,
                        sop_uid: img.sop_uid,
                        image: Box::new(image),
                    }
                }
                Err(error) => {
                    warn!("[rtimage_worker] RT Image {}: {error}", img.sop_uid);
                    TaskResult::RtImageFailed {
                        tab_id,
                        sop_uid: img.sop_uid,
                        error,
                    }
                }
            };
            if !wctx.send(msg) {
                return;
            }
        }
    });
}

/// Frame 1 and the header of one RT Image object. Shared by the MLC pane's
/// DRR loader (plan-53) and the RT Image set viewer (plan-87).
pub(super) fn rt_image_from_object(
    sop_uid: &str,
    obj: &DefaultDicomObject,
) -> Result<RtImage2d, String> {
    let decoded = obj
        .decode_pixel_data_frame(0)
        .map_err(|e| format!("could not decode pixel data: {e}"))?;
    let (slope, intercept) = super::frame_decode::rescale_from_header(obj);
    let frame = super::frame_decode::raw_frame_from_decoded(&decoded, 0, slope, intercept)?;
    let (rows, cols) = frame.dims();
    let (rows, cols) = (rows as usize, cols as usize);
    if rows == 0 || cols == 0 {
        return Err("empty image".to_owned());
    }
    let (pixels, monochrome1) = match &frame {
        RawFrame::Gray { invert, .. } => {
            let mut px = Vec::with_capacity(rows * cols);
            for r in 0..rows as u32 {
                for c in 0..cols as u32 {
                    px.push(frame.gray_value_at(r, c).unwrap_or(0.0) as f32);
                }
            }
            (px, *invert)
        }
        // A colour RT Image is unusual; its luminance is what is drawn.
        RawFrame::Rgb { rgba, .. } => (
            rgba.chunks_exact(4)
                .map(|p| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32)
                .collect(),
            false,
        ),
    };

    let window =
        super::frame_decode::window_from_header(obj).unwrap_or_else(|| percentile_window(&pixels));
    // −1: higher values mean less beam intensity. Applied on top of the
    // photometric interpretation, so the two cancel when both say "invert".
    let negative_sign = obj
        .element_opt(tags::PIXEL_INTENSITY_RELATIONSHIP_SIGN)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<i32>().ok())
        == Some(-1);

    Ok(RtImage2d {
        sop_uid: sop_uid.to_owned(),
        rows,
        cols,
        pixels,
        window,
        invert: monochrome1 ^ negative_sign,
        header: parse_rt_image_header(obj),
    })
}

/// A window over the 1st–99th percentile of the pixels — a DRR's own range,
/// without the few extreme values at its edge setting the contrast.
fn percentile_window(pixels: &[f32]) -> (f64, f64) {
    let mut v: Vec<f32> = pixels.iter().copied().filter(|p| p.is_finite()).collect();
    if v.is_empty() {
        return (0.0, 1.0);
    }
    v.sort_unstable_by(f32::total_cmp);
    let at = |q: f32| v[((v.len() - 1) as f32 * q).round() as usize] as f64;
    let (lo, hi) = (at(0.01), at(0.99));
    let (lo, hi) = if hi > lo {
        (lo, hi)
    } else {
        (v[0] as f64, v[v.len() - 1] as f64)
    };
    ((lo + hi) / 2.0, (hi - lo).max(1e-6))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_percentile_window_ignores_the_extremes() {
        let mut px: Vec<f32> = (0..1000).map(|i| i as f32 / 10.0).collect();
        px[0] = -1.0e6;
        px[999] = 1.0e6;
        let (c, w) = percentile_window(&px);
        assert!((c - 50.0).abs() < 1.0, "centre {c}");
        assert!((w - 98.0).abs() < 1.0, "width {w}");
    }

    #[test]
    fn a_flat_image_still_gets_a_usable_window() {
        let (_, w) = percentile_window(&[5.0; 16]);
        assert!(w > 0.0);
        assert_eq!(percentile_window(&[]), (0.0, 1.0));
    }
}
