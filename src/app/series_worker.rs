use log::error;
use std::sync::mpsc::{self};
use std::sync::{Arc, Mutex};

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use dicom_pixeldata::PixelDecoder;

use crate::backend::DicomBackend;
use crate::model::{RawFrame, compute_auto_window};

use super::types::TaskResult;

pub(super) struct InstanceResult {
    pub instance_number: i32,
    pub frames: Vec<RawFrame>,
    /// Pre-extracted window center/width from the DICOM header, if present.
    pub window: Option<(f64, f64)>,
    /// Physical voxel spacing in mm: (slice_distance, row_spacing, col_spacing).
    pub spacing_mm: Option<(f32, f32, f32)>,
    /// ImageOrientationPatient (0020,0037): six direction cosines.
    pub iop: Option<[f32; 6]>,
    /// PatientPosition (0018,5100) — how the patient lay in the scanner. The
    /// fallback source for the RT beam frame when the plan carries no patient
    /// setup; `None` when the instance states none or states nonsense.
    pub patient_position: Option<crate::model::PatientPosition>,
    /// DICOM Modality (0008,0060), uppercased — `"CT"`, `"MR"`, `"PT"`, etc.
    pub modality: Option<String>,
    /// SOPInstanceUID (0008,0018).
    pub sop_uid: String,
    /// SOPClassUID (0008,0016).
    pub sop_class_uid: String,
}

/// Decode all frames from an in-memory DICOM object.
pub(super) fn decode_instance(obj: DefaultDicomObject) -> Result<InstanceResult, String> {
    if obj
        .element_opt(Tag(0x7FE0, 0x0010))
        .ok()
        .flatten()
        .is_none()
    {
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
                // Geometry is filled in below, once the tags are parsed.
                image_position: None,
                image_orientation: None,
                pixel_spacing_mm: None,
            }
        };
        frames.push(frame);
    }

    // ImagePositionPatient (0020,0032): position of the first voxel in mm.
    let ipp: Option<[f32; 3]> = obj
        .element_opt(Tag(0x0020, 0x0032))
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let x = v.first()?.trim().parse::<f32>().ok()?;
            let y = v.get(1)?.trim().parse::<f32>().ok()?;
            let z = v.get(2)?.trim().parse::<f32>().ok()?;
            Some([x, y, z])
        });

    // ImageOrientationPatient (0020,0037): row + column direction cosines.
    let iop: Option<[f32; 6]> = obj
        .element_opt(Tag(0x0020, 0x0037))
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some([
                v.first()?.trim().parse::<f32>().ok()?,
                v.get(1)?.trim().parse::<f32>().ok()?,
                v.get(2)?.trim().parse::<f32>().ok()?,
                v.get(3)?.trim().parse::<f32>().ok()?,
                v.get(4)?.trim().parse::<f32>().ok()?,
                v.get(5)?.trim().parse::<f32>().ok()?,
            ])
        });

    // PatientPosition (0018,5100): HFS, FFS, HFP, …
    let patient_position = obj
        .element_opt(Tag(0x0018, 0x5100))
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .and_then(|s| crate::model::PatientPosition::parse(&s));

    // PixelSpacing (0028,0030): [row_spacing_mm, col_spacing_mm]
    let pixel_spacing = obj
        .element_opt(Tag(0x0028, 0x0030))
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok());
    let pixel_spacing_mm: Option<(f32, f32)> = pixel_spacing.and_then(|v| {
        let r = v.first()?.trim().parse::<f32>().ok()?;
        let c = v.get(1)?.trim().parse::<f32>().ok()?;
        Some((r, c))
    });
    let (row_spacing, col_spacing) = pixel_spacing_mm.unwrap_or((1.0, 1.0));

    // Stamp every Gray frame with this instance's patient-space geometry. A
    // series is not guaranteed to be geometrically homogeneous (see the doc on
    // `RawFrame::Gray::image_orientation`), so each frame has to carry its own.
    for frame in &mut frames {
        if let RawFrame::Gray {
            image_position,
            image_orientation,
            pixel_spacing_mm: frame_spacing,
            ..
        } = frame
        {
            *image_position = ipp;
            *image_orientation = iop;
            *frame_spacing = pixel_spacing_mm;
        }
    }

    // Prefer SpacingBetweenSlices (0018,0088) over SliceThickness (0018,0050).
    let slice_thickness = obj
        .element_opt(Tag(0x0018, 0x0050))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .map(|v| v as f32)
        .unwrap_or(1.0);
    let dz = obj
        .element_opt(Tag(0x0018, 0x0088))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .map(|v| v as f32)
        .unwrap_or(slice_thickness);

    let modality = obj
        .element_opt(Tag(0x0008, 0x0060))
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok().map(|s| s.trim().to_ascii_uppercase()))
        .filter(|s| !s.is_empty());

    let sop_uid = obj
        .element_opt(Tag(0x0008, 0x0018))
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok().map(|s| s.trim().to_owned()))
        .unwrap_or_default();

    let sop_class_uid = obj
        .element_opt(Tag(0x0008, 0x0016))
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok().map(|s| s.trim().to_owned()))
        .unwrap_or_default();

    Ok(InstanceResult {
        instance_number,
        frames,
        window,
        spacing_mm: Some((dz, row_spacing, col_spacing)),
        iop,
        patient_position,
        modality,
        sop_uid,
        sop_class_uid,
    })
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

    // obj_tx: retrieval thread sends in-memory objects here.
    // obj_rx: shared among decode workers.
    let (obj_tx, obj_rx) = mpsc::channel::<DefaultDicomObject>();
    let obj_rx = Arc::new(Mutex::new(obj_rx));

    // result_tx: decode workers send decoded instance results here.
    let (result_tx, result_rx) = mpsc::channel::<Result<InstanceResult, String>>();

    // ── Spawn decode workers ─────────────────────────────────────────────────
    let workers = 8usize;
    for _ in 0..workers {
        let obj_rx_r = Arc::clone(&obj_rx);
        let result_tx_r = result_tx.clone();
        std::thread::spawn(move || {
            loop {
                let obj = {
                    let guard = obj_rx_r.lock().unwrap();
                    guard.recv()
                };
                match obj {
                    Ok(o) => {
                        let _ = result_tx_r.send(decode_instance(o));
                    }
                    Err(_) => return,
                }
            }
        });
    }
    drop(result_tx);

    // ── Spawn retrieval thread ───────────────────────────────────────────────
    let study_uid_for_ref = study_uid.clone();
    let series_uid_for_ref = series_uid.clone();
    {
        let backend_r = Arc::clone(&backend);
        std::thread::spawn(move || {
            if let Err(e) = backend_r.get_series_objects(&study_uid, &series_uid, &mut |obj| {
                let _ = obj_tx.send(obj);
            }) {
                error!("Series retrieval error: {e}");
            }
        });
    }

    // ── Collect decoded results and forward to the UI ────────────────────────
    let mut wl_sent = false;
    let mut spacing_sent = false;
    let mut iop_sent = false;
    let mut patient_position_sent = false;
    let mut modality_sent = false;
    let mut native_ref_sent = false;
    let mut retrieved = 0usize;

    for result in result_rx {
        match result {
            Ok(InstanceResult {
                instance_number,
                frames,
                window,
                spacing_mm,
                iop,
                patient_position,
                modality,
                sop_uid,
                sop_class_uid,
            }) => {
                retrieved += 1;
                let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
                    tab_idx,
                    retrieved,
                    total: 0, // total unknown until retrieval is complete
                });

                // Use actual InstanceNumber as the sort key; negatives are treated as 0.
                let instance_order = instance_number.max(0) as usize;

                if !native_ref_sent && !sop_uid.is_empty() {
                    let _ = tx.send(TaskResult::SeriesViewerNativeRef {
                        tab_idx,
                        study_uid: study_uid_for_ref.clone(),
                        series_uid: series_uid_for_ref.clone(),
                        sop_uid: sop_uid.clone(),
                        sop_class_uid: sop_class_uid.clone(),
                        modality: modality.clone().unwrap_or_default(),
                    });
                    native_ref_sent = true;
                }

                for (frame_idx, frame) in frames.into_iter().enumerate() {
                    if !wl_sent {
                        let (wc, ww) = match window {
                            Some((c, w)) => (c, w),
                            None => compute_auto_window(&frame),
                        };
                        let _ = tx.send(TaskResult::SeriesViewerWl { tab_idx, wc, ww });
                        wl_sent = true;
                    }
                    if !spacing_sent {
                        if let Some(s) = spacing_mm {
                            let _ = tx.send(TaskResult::SeriesViewerSpacing {
                                tab_idx,
                                spacing_mm: s,
                            });
                        }
                        spacing_sent = true;
                    }
                    if !iop_sent {
                        if let Some(o) = iop {
                            let _ = tx.send(TaskResult::SeriesViewerIop { tab_idx, iop: o });
                        }
                        iop_sent = true;
                    }
                    if !patient_position_sent {
                        if let Some(p) = patient_position {
                            let _ = tx.send(TaskResult::SeriesViewerPatientPosition {
                                tab_idx,
                                patient_position: p,
                            });
                        }
                        patient_position_sent = true;
                    }
                    if !modality_sent {
                        if let Some(m) = modality.clone() {
                            let _ = tx.send(TaskResult::SeriesViewerModality {
                                tab_idx,
                                modality: m,
                            });
                        }
                        modality_sent = true;
                    }
                    let _ = tx.send(TaskResult::SeriesViewerFrame {
                        tab_idx,
                        instance_order,
                        frame_in_instance: frame_idx,
                        frame,
                        sop_uid: sop_uid.clone(),
                    });
                }
                ctx.request_repaint();
            }
            Err(err) => {
                let _ = tx.send(TaskResult::SeriesViewerError {
                    tab_idx,
                    error: err,
                });
                ctx.request_repaint();
                return;
            }
        }
    }

    // Now the actual frame count is known.
    let _ = tx.send(TaskResult::SeriesViewerTotal {
        tab_idx,
        total: retrieved,
    });
    let _ = tx.send(TaskResult::SeriesViewerDone { tab_idx });
    ctx.request_repaint();
}
