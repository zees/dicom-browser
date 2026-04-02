use std::sync::{
    Arc,
    mpsc::{self},
};

use dicom_object::open_file as dicom_open_file;

use crate::backend::DicomBackend;
use crate::ui::series_viewer::{compute_auto_window, RawFrame};

use super::types::TaskResult;

pub(super) fn decode_series_frames(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    instances: Vec<(String, String, i32)>,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    use dicom_core::Tag;
    use dicom_pixeldata::PixelDecoder;

    const MULTIFRAME_CLASSES: &[&str] = &[
        "1.2.840.10008.5.1.4.1.1.2.1",
        "1.2.840.10008.5.1.4.1.1.4.1",
        "1.2.840.10008.5.1.4.1.1.4.2",
        "1.2.840.10008.5.1.4.1.1.12.1.1",
        "1.2.840.10008.5.1.4.1.1.12.2.1",
        "1.2.840.10008.5.1.4.1.1.20",
        "1.2.840.10008.5.1.4.1.1.128",
        "1.2.840.10008.5.1.4.1.1.130",
        "1.2.840.10008.5.1.4.1.1.77.1.5.4",
        "1.2.840.10008.5.1.4.1.1.7",
    ];

    let mut ordered = instances;
    let is_multiframe = MULTIFRAME_CLASSES.contains(&ordered[0].1.as_str());
    if !is_multiframe {
        ordered.sort_by_key(|(_, _, num)| *num);
        let total = ordered.len();
        let _ = tx.send(TaskResult::SeriesViewerTotal { tab_idx, total });
        let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
            tab_idx,
            retrieved: 0,
            total,
        });
        ctx.request_repaint();
    }

    let total_instances = ordered.len();

    let workers = usize::min(10, total_instances.max(1));
    let (job_tx, job_rx) = mpsc::channel::<(usize, String, String)>();
    let job_rx = std::sync::Arc::new(std::sync::Mutex::new(job_rx));
    let (path_tx, path_rx) = mpsc::channel::<(usize, Result<std::path::PathBuf, String>)>();

    for _ in 0..workers {
        let backend_r = Arc::clone(&backend);
        let study_uid_r = study_uid.clone();
        let series_uid_r = series_uid.clone();
        let job_rx_r = std::sync::Arc::clone(&job_rx);
        let path_tx_r = path_tx.clone();
        std::thread::spawn(move || loop {
            let job = {
                let guard = job_rx_r.lock();
                match guard {
                    Ok(rx) => rx.recv(),
                    Err(_) => return,
                }
            };
            let (idx, sop, class) = match job {
                Ok(j) => j,
                Err(_) => return,
            };

            let out = backend_r
                .get_instance(&study_uid_r, &series_uid_r, &sop, &class)
                .map_err(|e| format!("Could not retrieve instance {sop}: {e}"));
            let _ = path_tx_r.send((idx, out));
        });
    }
    drop(path_tx);

    for (idx, (sop, class, _)) in ordered.iter().enumerate() {
        let _ = job_tx.send((idx, sop.clone(), class.clone()));
    }
    drop(job_tx);

    let mut retrieved_count = 0usize;
    let mut decoded_instances = 0usize;
    let mut wl_sent = false;
    let mut window_center: Option<f64> = None;
    let mut window_width: Option<f64> = None;

    while decoded_instances < total_instances {
        let (instance_order, retrieved) = match path_rx.recv() {
            Ok(v) => v,
            Err(_) => break,
        };

        let path = match retrieved {
            Ok(path) => {
                retrieved_count += 1;
                if !is_multiframe {
                    let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
                        tab_idx,
                        retrieved: retrieved_count,
                        total: total_instances,
                    });
                    ctx.request_repaint();
                }
                path
            }
            Err(err) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: err,
                });
                ctx.request_repaint();
                return;
            }
        };

        decoded_instances += 1;

        let obj = match dicom_open_file(&path) {
            Ok(o) => o,
            Err(e) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: format!("Could not open {}: {e}", path.display()),
                });
                ctx.request_repaint();
                return;
            }
        };

        if !wl_sent {
            if obj.element_opt(Tag(0x7FE0, 0x0010)).ok().flatten().is_none() {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: "This series has no pixel data.".to_owned(),
                });
                ctx.request_repaint();
                return;
            }

            window_center = obj
                .element_opt(Tag(0x0028, 0x1050))
                .ok()
                .flatten()
                .and_then(|e| e.to_float64().ok());
            window_width = obj
                .element_opt(Tag(0x0028, 0x1051))
                .ok()
                .flatten()
                .and_then(|e| e.to_float64().ok());
        }

        let decoded = match obj.decode_pixel_data() {
            Ok(d) => d,
            Err(e) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: format!("Could not decode pixel data: {e}"),
                });
                ctx.request_repaint();
                return;
            }
        };

        let nframes = decoded.number_of_frames();
        let rows = decoded.rows();
        let cols = decoded.columns();
        let bits = decoded.bits_allocated();
        let repr = decoded.pixel_representation() as u16;
        let photometric = decoded.photometric_interpretation().to_string();
        let invert = photometric.contains("MONOCHROME1");

        let slope: f64 = obj
            .element_opt(Tag(0x0028, 0x1053))
            .ok()
            .flatten()
            .and_then(|e| e.to_float64().ok())
            .unwrap_or(1.0);
        let intercept: f64 = obj
            .element_opt(Tag(0x0028, 0x1052))
            .ok()
            .flatten()
            .and_then(|e| e.to_float64().ok())
            .unwrap_or(0.0);

        for frame_idx in 0..nframes {
            let raw = match decoded.frame_data(frame_idx) {
                Ok(d) => d.to_vec(),
                Err(e) => {
                    let _ = tx.send(TaskResult::SeriesViewerError {
                        tab_idx,
                        error: format!("Frame {frame_idx} decode error: {e}"),
                    });
                    ctx.request_repaint();
                    return;
                }
            };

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
                                let g = (y - 0.344_136 * cb - 0.714_136 * cr).clamp(0.0, 255.0)
                                    as u8;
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

            if !wl_sent {
                let (wc, ww) = match (window_center, window_width) {
                    (Some(c), Some(w)) if w > 0.0 => (c, w),
                    _ => compute_auto_window(&frame),
                };
                let _ = tx.send(TaskResult::SeriesViewerWl { tab_idx, wc, ww });
                wl_sent = true;
            }

            let _ = tx.send(TaskResult::SeriesViewerFrame {
                tab_idx,
                instance_order,
                frame_in_instance: frame_idx as usize,
                frame,
            });
            ctx.request_repaint();
        }
    }

    let _ = tx.send(TaskResult::SeriesViewerDone { tab_idx });
    ctx.request_repaint();
}
