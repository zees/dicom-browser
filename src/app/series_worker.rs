use crate::app::types::TabId;
use log::{debug, error};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self};
use std::sync::{Arc, Mutex};

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use dicom_pixeldata::PixelDecoder;

use crate::backend::DicomBackend;
use crate::model::{MrAcquisition, RawFrame, compute_auto_window};

use super::types::TaskResult;

// MR acquisition parameters (plan-38). Read only for MR instances, where they
// tell the 3-D surface extraction what "bright" and "dark" mean.
const TAG_REPETITION_TIME: Tag = Tag(0x0018, 0x0080);
const TAG_ECHO_TIME: Tag = Tag(0x0018, 0x0081);
const TAG_INVERSION_TIME: Tag = Tag(0x0018, 0x0082);
const TAG_SCANNING_SEQUENCE: Tag = Tag(0x0018, 0x0020);
const TAG_SCAN_OPTIONS: Tag = Tag(0x0018, 0x0022);
const TAG_BODY_PART_EXAMINED: Tag = Tag(0x0018, 0x0015);
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);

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
    /// What kind of MR acquisition this is (plan-38) — `None` for every other
    /// modality, where the question does not arise.
    pub mr: Option<MrAcquisition>,
    /// FrameOfReferenceUID (0020,0052); empty when absent. The defacing tool
    /// (plan-57) names the frame its geometry is in.
    pub frame_of_reference_uid: String,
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

    let window = super::frame_decode::window_from_header(&obj);
    let (slope, intercept) = super::frame_decode::rescale_from_header(&obj);

    let decoded = obj
        .decode_pixel_data()
        .map_err(|e| format!("Could not decode pixel data: {e}"))?;

    let nframes = decoded.number_of_frames();

    // Geometry is stamped onto the frames below, once the tags are parsed.
    let mut frames = Vec::with_capacity(nframes as usize);
    for frame_idx in 0..nframes {
        frames.push(super::frame_decode::raw_frame_from_decoded(
            &decoded, frame_idx, slope, intercept,
        )?);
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
    // Only the magnitude counts: the stack is sorted along the normal, and
    // some scanners (Philips) write a negative spacing for a descending
    // acquisition — taken as is, it mirrors the volume.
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
        .map(|v| v.abs() as f32)
        .filter(|v| v.is_finite() && *v > 0.0)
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

    let mr = (modality.as_deref() == Some("MR")).then(|| mr_acquisition(&obj));

    let frame_of_reference_uid = obj
        .element_opt(Tag(0x0020, 0x0052))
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
        mr,
        frame_of_reference_uid,
    })
}

/// Probe one MR instance for what its sequence was (plan-38).
///
/// Every tag here is optional and frequently absent or vendor-flavoured, so
/// nothing is required and nothing fails: a blank read simply reaches
/// [`crate::model::mr_acquisition::classify`] as `None`/`""`, which answers
/// `Unknown` — the value every consumer already has to handle.
fn mr_acquisition(obj: &DefaultDicomObject) -> MrAcquisition {
    let ms = |tag: Tag| {
        obj.element_opt(tag)
            .ok()
            .flatten()
            .and_then(|e| e.to_float64().ok())
    };
    let text = |tag: Tag| {
        obj.element_opt(tag)
            .ok()
            .flatten()
            .and_then(|e| e.to_str().ok().map(|s| s.trim().to_owned()))
            .unwrap_or_default()
    };

    crate::model::mr_acquisition::classify(
        ms(TAG_REPETITION_TIME),
        ms(TAG_ECHO_TIME),
        ms(TAG_INVERSION_TIME),
        &text(TAG_SCAN_OPTIONS),
        &text(TAG_SCANNING_SEQUENCE),
        &text(TAG_SERIES_DESCRIPTION),
        &text(TAG_BODY_PART_EXAMINED),
    )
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
    tab_id: TabId,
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
    // Instance count, published by the backend as soon as it knows it — before
    // the first object arrives. 0 means "not known", which keeps the
    // indeterminate spinner (plan-32 §3.6).
    let retrieve_total = Arc::new(AtomicUsize::new(0));
    // The retrieval result is read once the decode side has drained: a
    // series where nothing arrived must end the tab with the backend's error
    // (e.g. a DICOMweb server refusing the configured encoding), not with an
    // empty `SeriesViewerDone` that leaves it "building" forever.
    let retrieval = {
        let backend_r = Arc::clone(&backend);
        let retrieve_total = Arc::clone(&retrieve_total);
        std::thread::spawn(move || {
            let result = backend_r.get_series_objects_with_total(
                &study_uid,
                &series_uid,
                &mut |total| retrieve_total.store(total, Ordering::Relaxed),
                &mut |obj| {
                    let _ = obj_tx.send(obj);
                },
            );
            if let Err(e) = &result {
                error!("Series retrieval error: {e}");
            }
            result
        })
    };

    // ── Collect decoded results and forward to the UI ────────────────────────
    let mut wl_sent = false;
    let mut spacing_sent = false;
    let mut iop_sent = false;
    let mut patient_position_sent = false;
    let mut modality_sent = false;
    let mut mr_sent = false;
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
                mr,
                frame_of_reference_uid,
            }) => {
                retrieved += 1;
                let _ = tx.send(TaskResult::SeriesViewerRetrieveProgress {
                    tab_id,
                    retrieved,
                    // 0 while the backend could not state a count up front; the
                    // tab then keeps its indeterminate spinner.
                    total: retrieve_total.load(Ordering::Relaxed),
                });

                // Use actual InstanceNumber as the sort key; negatives are treated as 0.
                let instance_order = instance_number.max(0) as usize;

                if !native_ref_sent && !sop_uid.is_empty() {
                    let _ = tx.send(TaskResult::SeriesViewerNativeRef {
                        tab_id,
                        instance: crate::backend::InstanceRef::new(
                            &study_uid_for_ref,
                            &series_uid_for_ref,
                            &sop_uid,
                            &sop_class_uid,
                        ),
                        modality: modality.clone().unwrap_or_default(),
                        frame_of_reference_uid: frame_of_reference_uid.clone(),
                    });
                    native_ref_sent = true;
                }

                for (frame_idx, frame) in frames.into_iter().enumerate() {
                    if !wl_sent {
                        let (wc, ww) = match window {
                            Some((c, w)) => (c, w),
                            None => compute_auto_window(&frame),
                        };
                        let _ = tx.send(TaskResult::SeriesViewerWl { tab_id, wc, ww });
                        wl_sent = true;
                    }
                    if !spacing_sent {
                        if let Some(s) = spacing_mm {
                            let _ = tx.send(TaskResult::SeriesViewerSpacing {
                                tab_id,
                                spacing_mm: s,
                            });
                        }
                        spacing_sent = true;
                    }
                    if !iop_sent {
                        if let Some(o) = iop {
                            let _ = tx.send(TaskResult::SeriesViewerIop { tab_id, iop: o });
                        }
                        iop_sent = true;
                    }
                    if !patient_position_sent {
                        if let Some(p) = patient_position {
                            let _ = tx.send(TaskResult::SeriesViewerPatientPosition {
                                tab_id,
                                patient_position: p,
                            });
                        }
                        patient_position_sent = true;
                    }
                    if !modality_sent {
                        if let Some(m) = modality.clone() {
                            let _ = tx.send(TaskResult::SeriesViewerModality {
                                tab_id,
                                modality: m,
                            });
                        }
                        modality_sent = true;
                    }
                    if !mr_sent {
                        if let Some(mr) = mr {
                            debug!("MR acquisition: {}", mr.summary());
                            let _ = tx.send(TaskResult::SeriesViewerMrAcquisition { tab_id, mr });
                        }
                        mr_sent = true;
                    }
                    let _ = tx.send(TaskResult::SeriesViewerFrame {
                        tab_id,
                        instance_order,
                        frame_in_instance: frame_idx,
                        frame,
                        sop_uid: sop_uid.clone(),
                    });
                }
                ctx.request_repaint();
            }
            Err(err) => {
                let _ = tx.send(TaskResult::SeriesViewerError { tab_id, error: err });
                ctx.request_repaint();
                return;
            }
        }
    }

    // `result_rx` only closes once the retrieval thread has dropped `obj_tx`,
    // so this join does not wait on the network.
    let retrieval_error = match retrieval.join() {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("Series retrieval thread panicked.".to_owned()),
    };
    if retrieved == 0 {
        let error = retrieval_error
            .unwrap_or_else(|| "No instances could be retrieved for this series.".to_owned());
        let _ = tx.send(TaskResult::SeriesViewerError {
            tab_id,
            error: format!("Could not retrieve series: {error}"),
        });
        ctx.request_repaint();
        return;
    }
    if let Some(error) = retrieval_error {
        // Some instances made it: build what we have and say what is missing.
        let _ = tx.send(TaskResult::SeriesViewerWarning {
            tab_id,
            message: format!("Series retrieval was incomplete: {error}"),
        });
    }

    // Now the actual frame count is known.
    let _ = tx.send(TaskResult::SeriesViewerTotal {
        tab_id,
        total: retrieved,
    });
    let _ = tx.send(TaskResult::SeriesViewerDone { tab_id });
    ctx.request_repaint();
}
