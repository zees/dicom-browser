use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{self};

use dicom_core::Tag;
use dicom_object::open_file as dicom_open_file;
use dicom_pixeldata::PixelDecoder;

use crate::backend::DicomBackend;
use crate::ui::series_viewer::{compute_auto_window, RawFrame};

use super::types::TaskResult;


struct InstanceResult {
    instance_number: i32,
    frames: Vec<RawFrame>,
    /// Pre-extracted window center/width from the DICOM header, if present.
    window: Option<(f64, f64)>,
}

/// Decode all frames from one DICOM temp file.
fn decode_instance_file(path: &PathBuf) -> Result<InstanceResult, String> {
    let obj = dicom_open_file(path)
        .map_err(|e| format!("Could not open {}: {e}", path.display()))?;

    if obj.element_opt(Tag(0x7FE0, 0x0010)).ok().flatten().is_none() {
        return Err("This series has no pixel data.".to_owned());
    }

    let instance_number = obj
        .element_opt(Tag(0x0020, 0x0013))
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<i32>().ok())
        .unwrap_or(0);

    let window_center = obj
        .element_opt(Tag(0x0028, 0x1050))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok());
    let window_width = obj
        .element_opt(Tag(0x0028, 0x1051))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok());
    let window = match (window_center, window_width) {
        (Some(c), Some(w)) if w > 0.0 => Some((c, w)),
        _ => None,
    };

    let slope = obj
        .element_opt(Tag(0x0028, 0x1053))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(1.0);
    let intercept = obj
        .element_opt(Tag(0x0028, 0x1052))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(0.0);

    let decoded = obj
        .decode_pixel_data()
        .map_err(|e| format!("Could not decode pixel data: {e}"))?;

    let nframes = decoded.number_of_frames();
    let rows = decoded.rows();
    let cols = decoded.columns();
    let bits = decoded.bits_allocated();
    let repr = decoded.pixel_representation() as u16;
    let photometric = decoded.photometric_interpretation().to_string();
    let invert = photometric.contains("MONOCHROME1");

    let mut frames = Vec::with_capacity(nframes as usize);
    for frame_idx in 0..nframes {
        let raw = decoded
            .frame_data(frame_idx)
            .map_err(|e| format!("Frame {frame_idx} decode error: {e}"))?
            .to_vec();

        let frame = if photometric.contains("RGB") || photometric.contains("YBR") {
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
            RawFrame::Rgb { rgba, rows, cols }
        } else {
            RawFrame::Gray {
                bytes: raw,
                rows,
                cols,
                bits_allocated: bits,
                pixel_repr: repr,
                rescale_slope: slope,
                rescale_intercept: intercept,
                invert,
            }
        };
        frames.push(frame);
    }

    Ok(InstanceResult { instance_number, frames, window })
}

/// Retrieve and decode all frames of a series using a single C-GET association,
/// then decode instances in parallel using a worker pool.
///
/// Retrieval and decoding are pipelined: decode workers start processing
/// instances as soon as they arrive on the wire, overlapping network I/O
/// with CPU-bound pixel decoding.
pub(super) fn decode_series_frames(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    // ── Pipeline: retrieval → decode ────────────────────────────────────────

    // path_tx: retrieval thread sends received temp files here.
    // path_rx: shared among decode workers.
    let (path_tx, path_rx) = mpsc::channel::<PathBuf>();
    let path_rx = Arc::new(Mutex::new(path_rx));

    // result_tx: decode workers send decoded instance results here.
    let (result_tx, result_rx) = mpsc::channel::<Result<InstanceResult, String>>();

    // ── Spawn decode workers ─────────────────────────────────────────────────
    // Number of workers is capped so we don't overwhelm memory with large
    // series (each worker may hold a decoded volume in memory temporarily).
    let workers = 8usize;
    for _ in 0..workers {
        let path_rx_r = Arc::clone(&path_rx);
        let result_tx_r = result_tx.clone();
        std::thread::spawn(move || loop {
            let path = {
                let guard = path_rx_r.lock().unwrap();
                guard.recv()
            };
            match path {
                Ok(p) => {
                    let _ = result_tx_r.send(decode_instance_file(&p));
                }
                Err(_) => return, // retrieval finished, shut down
            }
        });
    }
    // Drop the extra result_tx so the channel closes when all workers finish.
    drop(result_tx);

    // ── Spawn retrieval thread (single series-level C-GET association) ───────
    {
        let backend_r = Arc::clone(&backend);
        std::thread::spawn(move || {
            if let Err(e) =
                backend_r.get_series(&study_uid, &series_uid, &mut |path| {
                    let _ = path_tx.send(path);
                })
            {
                eprintln!("Series retrieval error: {e}");
            }
            // Dropping path_tx signals decode workers that no more paths are coming.
        });
    }

    // ── Collect decoded results and forward to the UI ────────────────────────
    let mut wl_sent = false;
    let mut retrieved = 0usize;

    for result in result_rx {
        match result {
            Ok(InstanceResult { instance_number, frames, window }) => {
                retrieved += 1;
                let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
                    tab_idx,
                    retrieved,
                    total: 0, // total unknown until retrieval is complete
                });

                // Use actual InstanceNumber as the sort key; negatives are treated as 0.
                let instance_order = instance_number.max(0) as usize;

                for (frame_idx, frame) in frames.into_iter().enumerate() {
                    if !wl_sent {
                        let (wc, ww) = match window {
                            Some((c, w)) => (c, w),
                            None => compute_auto_window(&frame),
                        };
                        let _ = tx.send(TaskResult::SeriesViewerWl { tab_idx, wc, ww });
                        wl_sent = true;
                    }
                    let _ = tx.send(TaskResult::SeriesViewerFrame {
                        tab_idx,
                        instance_order,
                        frame_in_instance: frame_idx,
                        frame,
                    });
                }
                ctx.request_repaint();
            }
            Err(err) => {
                let _ = tx.send(TaskResult::SeriesViewerError { tab_idx, error: err });
                ctx.request_repaint();
                return;
            }
        }
    }

    // Now the actual frame count is known.
    let _ = tx.send(TaskResult::SeriesViewerTotal { tab_idx, total: retrieved });
    let _ = tx.send(TaskResult::SeriesViewerDone { tab_idx });
    ctx.request_repaint();
}
