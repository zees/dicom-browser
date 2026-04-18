use std::collections::HashMap;
use std::sync::Arc;
use std::sync::{mpsc, Mutex};

use dicom_core::Tag;
use dicom_core::DicomValue;
use dicom_object::DefaultDicomObject;
use dicom_pixeldata::PixelDecoder;

use crate::backend::{DicomBackend, Patient};
use crate::volume::{ImageVolume, RawFrame};

use super::types::TaskResult;

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Load and parse a Spatial Registration instance, then decode both referenced
/// image series.  Results are sent as a single [`TaskResult::RegViewerReady`].
pub(super) fn load_registration(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    patients: Vec<Patient>,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    let result = do_load(
        backend,
        &study_uid,
        &series_uid,
        &sop_uid,
        &sop_class_uid,
        &patients,
        tab_idx,
        &tx,
        &ctx,
    );

    match result {
        Ok(ready) => {
            let _ = tx.send(ready);
        }
        Err(e) => {
            let _ = tx.send(TaskResult::RegViewerError { tab_idx, error: e });
        }
    }
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// Internal types
// ---------------------------------------------------------------------------

/// One decoded instance with spatial metadata.
struct RegInstanceResult {
    instance_number: i32,
    frames: Vec<RawFrame>,
    window: Option<(f64, f64)>,
    spacing_mm: Option<(f32, f32, f32)>,
    image_position: Option<[f32; 3]>,
    image_orientation: Option<[f32; 6]>,
}

/// Parsed item from the DICOM Registration Sequence.
struct RegSeqItem {
    series_uid: String,
    matrix: [[f32; 4]; 4],
}

// ---------------------------------------------------------------------------
// Main loading logic
// ---------------------------------------------------------------------------

fn do_load(
    backend: Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
    patients: &[Patient],
    tab_idx: usize,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Result<TaskResult, String> {
    // 1 – Fetch the REG DICOM object.
    let reg_obj = backend
        .get_instance_object(study_uid, series_uid, sop_uid, sop_class_uid)
        .map_err(|e| format!("Failed to retrieve REG instance: {e}"))?;

    // 2 – Parse the Registration Sequence.
    let (fixed_item, moving_item, series_to_study) =
        parse_registration_sequence(&reg_obj, study_uid)?;

    // 3 – Resolve study UIDs for both referenced series.
    //     Priority: patient tree → series_to_study map from the REG object → REG's own study.
    let fixed_study_uid =
        find_study_uid_for_series(&fixed_item.series_uid, patients)
            .or_else(|| series_to_study.get(&fixed_item.series_uid).cloned())
            .unwrap_or_else(|| study_uid.to_owned());
    let moving_study_uid =
        find_study_uid_for_series(&moving_item.series_uid, patients)
            .or_else(|| series_to_study.get(&moving_item.series_uid).cloned())
            .unwrap_or_else(|| study_uid.to_owned());

    // Report progress.
    let _ = tx.send(TaskResult::RegViewerStatus {
        tab_idx,
        message: "Loading fixed series…".to_owned(),
    });
    ctx.request_repaint();

    // 4 – Decode fixed series.
    let fixed_instances = decode_reg_series(
        Arc::clone(&backend),
        &fixed_study_uid,
        &fixed_item.series_uid,
    )?;

    let _ = tx.send(TaskResult::RegViewerStatus {
        tab_idx,
        message: "Loading moving series…".to_owned(),
    });
    ctx.request_repaint();

    // 5 – Decode moving series.
    let moving_instances = decode_reg_series(
        Arc::clone(&backend),
        &moving_study_uid,
        &moving_item.series_uid,
    )?;

    // 6 – Build volumes from decoded instances.
    let fixed_vol = build_reg_volume("fixed image", fixed_instances)?;
    let moving_vol = build_reg_volume("moving image", moving_instances)?;

    // 7 – Compute the inverse of the registration matrix (moving→fixed).
    let reg_matrix = moving_item.matrix;
    let reg_matrix_inv = invert_4x4(&reg_matrix)
        .ok_or_else(|| "Registration matrix is singular; cannot invert".to_owned())?;

    // Auto window/level from the fixed volume's first slice.
    let (wc, ww) = auto_window_from_volume(&fixed_vol.volume);

    Ok(TaskResult::RegViewerReady {
        tab_idx,
        fixed: fixed_vol,
        moving: moving_vol,
        reg_matrix,
        reg_matrix_inv,
        window_center: wc,
        window_width: ww,
    })
}

// ---------------------------------------------------------------------------
// Per-series parallel decode
// ---------------------------------------------------------------------------

fn decode_reg_series(
    backend: Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
) -> Result<Vec<RegInstanceResult>, String> {
    let (obj_tx, obj_rx) = mpsc::channel::<DefaultDicomObject>();
    let obj_rx = Arc::new(Mutex::new(obj_rx));

    let (result_tx, result_rx) =
        mpsc::channel::<Result<RegInstanceResult, String>>();

    // Spawn decode workers.
    for _ in 0..4usize {
        let rx = Arc::clone(&obj_rx);
        let tx = result_tx.clone();
        std::thread::spawn(move || loop {
            let obj = { rx.lock().unwrap().recv() };
            match obj {
                Ok(o) => { let _ = tx.send(decode_reg_instance(o)); }
                Err(_) => return,
            }
        });
    }
    drop(result_tx);

    // Retrieval thread.
    {
        let backend_r = Arc::clone(&backend);
        let study  = study_uid.to_owned();
        let series = series_uid.to_owned();
        std::thread::spawn(move || {
            if let Err(e) = backend_r.get_series_objects(&study, &series, &mut |obj| {
                let _ = obj_tx.send(obj);
            }) {
                eprintln!("REG series retrieval error: {e}");
            }
        });
    }

    let mut instances: Vec<RegInstanceResult> = result_rx
        .into_iter()
        .collect::<Result<Vec<_>, String>>()?;

    // Sort by instance number.
    instances.sort_by_key(|r| r.instance_number);
    Ok(instances)
}

fn decode_reg_instance(obj: DefaultDicomObject) -> Result<RegInstanceResult, String> {
    if obj.element_opt(Tag(0x7FE0, 0x0010)).ok().flatten().is_none() {
        return Err("Instance has no pixel data".to_owned());
    }

    let instance_number = obj
        .element_opt(Tag(0x0020, 0x0013)).ok().flatten()
        .and_then(|e| e.to_int::<i32>().ok())
        .unwrap_or(0);

    let window_center = obj
        .element_opt(Tag(0x0028, 0x1050)).ok().flatten()
        .and_then(|e| e.to_float64().ok());
    let window_width = obj
        .element_opt(Tag(0x0028, 0x1051)).ok().flatten()
        .and_then(|e| e.to_float64().ok());
    let window = match (window_center, window_width) {
        (Some(c), Some(w)) if w > 0.0 => Some((c, w)),
        _ => None,
    };

    let slope = obj
        .element_opt(Tag(0x0028, 0x1053)).ok().flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(1.0);
    let intercept = obj
        .element_opt(Tag(0x0028, 0x1052)).ok().flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(0.0);

    // ImagePositionPatient (0020,0032)
    let image_position: Option<[f32; 3]> = obj
        .element_opt(Tag(0x0020, 0x0032)).ok().flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let x = v.first()?.trim().parse::<f32>().ok()?;
            let y = v.get(1)?.trim().parse::<f32>().ok()?;
            let z = v.get(2)?.trim().parse::<f32>().ok()?;
            Some([x, y, z])
        });

    // ImageOrientationPatient (0020,0037)
    let image_orientation: Option<[f32; 6]> = obj
        .element_opt(Tag(0x0020, 0x0037)).ok().flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let vals: Vec<f32> = v.iter()
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            if vals.len() >= 6 {
                Some([vals[0], vals[1], vals[2], vals[3], vals[4], vals[5]])
            } else {
                None
            }
        });

    // PixelSpacing (0028,0030)
    let pixel_spacing = obj
        .element_opt(Tag(0x0028, 0x0030)).ok().flatten()
        .and_then(|e| e.strings().ok());
    let (row_spacing, col_spacing) = pixel_spacing
        .and_then(|v| {
            let r = v.first()?.trim().parse::<f32>().ok()?;
            let c = v.get(1)?.trim().parse::<f32>().ok()?;
            Some((r, c))
        })
        .unwrap_or((1.0, 1.0));

    let slice_thickness = obj
        .element_opt(Tag(0x0018, 0x0050)).ok().flatten()
        .and_then(|e| e.to_float64().ok())
        .map(|v| v as f32)
        .unwrap_or(1.0);
    let dz = obj
        .element_opt(Tag(0x0018, 0x0088)).ok().flatten()
        .and_then(|e| e.to_float64().ok())
        .map(|v| v as f32)
        .unwrap_or(slice_thickness);

    // Decode pixel data.
    let decoded = obj
        .decode_pixel_data()
        .map_err(|e| format!("Pixel decode error: {e}"))?;

    let nframes = decoded.number_of_frames();
    let rows    = decoded.rows();
    let cols    = decoded.columns();
    let bits    = decoded.bits_allocated();
    let repr    = decoded.pixel_representation() as u16;
    let photometric = decoded.photometric_interpretation().to_string();
    let invert  = photometric.contains("MONOCHROME1");

    let mut frames = Vec::with_capacity(nframes as usize);
    for frame_idx in 0..nframes {
        let raw = decoded
            .frame_data(frame_idx)
            .map_err(|e| format!("Frame {frame_idx} error: {e}"))?
            .to_vec();

        let frame = if photometric.contains("RGB") || photometric.contains("YBR") {
            // Fallback – not expected for CT/MR but handle gracefully.
            RawFrame::Rgb {
                rgba: raw.chunks(3)
                    .flat_map(|px| {
                        let (r, g, b) = if px.len() >= 3 {
                            (px[0], px[1], px[2])
                        } else { (0, 0, 0) };
                        [r, g, b, 255u8]
                    })
                    .collect(),
                rows,
                cols,
            }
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
                image_position: None,
            }
        };
        frames.push(frame);
    }

    Ok(RegInstanceResult {
        instance_number,
        frames,
        window,
        spacing_mm: Some((dz, row_spacing, col_spacing)),
        image_position,
        image_orientation,
    })
}

// ---------------------------------------------------------------------------
// RegVolume assembly
// ---------------------------------------------------------------------------

/// Build a [`crate::ui::reg_viewer::RegVolume`] from decoded instances.
///
/// This is a free function so it can be called from the worker without importing
/// the viewer module (which lives in `crate::ui`).  The caller re-wraps the
/// returned data into `RegVolume` inside the task handler.
pub(super) fn build_reg_volume(
    label: &str,
    instances: Vec<RegInstanceResult>,
) -> Result<crate::ui::reg_viewer::RegVolume, String> {
    if instances.is_empty() {
        return Err(format!("Could not build {label} volume: no instances were decoded"));
    }

    let iop = instances.iter()
        .find_map(|r| r.image_orientation)
        .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    let spacing_mm = instances.iter()
        .find_map(|r| r.spacing_mm)
        .unwrap_or((1.0, 1.0, 1.0));

    // Collect window from first instance that has it.
    let _window = instances.iter().find_map(|r| r.window);

    // Collect all frames in slice order.
    let mut all_frames: Vec<RawFrame> = Vec::new();
    let mut slice_ipp: Vec<[f32; 3]>  = Vec::new();
    for inst in &instances {
        for (fi, frame) in inst.frames.iter().enumerate() {
            all_frames.push(frame.clone());
            let ipp = inst.image_position.unwrap_or([0.0, 0.0, fi as f32]);
            slice_ipp.push(ipp);
        }
    }

    if all_frames.is_empty() {
        return Err(format!(
            "Could not build {label} volume: {n} instance(s) decoded but none contained pixel data",
            n = instances.len(),
        ));
    }

    // Diagnose mixed dimensions or RGB frames before handing off to ImageVolume::build.
    let (ref_rows, ref_cols) = all_frames[0].dims();
    for (i, frame) in all_frames.iter().enumerate() {
        match frame {
            RawFrame::Rgb { .. } => {
                return Err(format!(
                    "Could not build {label} volume: frame {i} is RGB — only grayscale series are supported",
                ));
            }
            RawFrame::Gray { rows, cols, .. } => {
                if *rows != ref_rows || *cols != ref_cols {
                    return Err(format!(
                        "Could not build {label} volume: frame {i} has dimensions {rows}×{cols} \
                         but frame 0 is {ref_rows}×{ref_cols} — all frames must have the same size",
                    ));
                }
            }
        }
    }

    let volume = ImageVolume::build(&all_frames, Some(spacing_mm), None, |_| {})
        .ok_or_else(|| format!("Could not build {label} volume: ImageVolume::build failed unexpectedly"))?;

    Ok(crate::ui::reg_viewer::RegVolume {
        volume,
        slice_ipp,
        iop,
    })
}

// ---------------------------------------------------------------------------
// REG sequence parsing
// ---------------------------------------------------------------------------

/// Read a trimmed, non-empty UID string from `tag` in `item`. Returns `None` if absent or empty.
fn read_uid(item: &dicom_object::mem::InMemDicomObject, tag: Tag) -> Option<String> {
    let s = item.element(tag).ok()?.to_str().unwrap_or_default().trim().to_owned();
    if s.is_empty() { None } else { Some(s) }
}

/// Scan one Referenced Series Sequence (0008,1115) block and populate:
/// - `sop_to_series`: SOP Instance UID → Series Instance UID
/// - `series_to_study`: Series Instance UID → Study Instance UID (only when `study_uid` is given)
fn scan_ref_series_seq(
    items: &[dicom_object::mem::InMemDicomObject],
    study_uid: Option<&str>,
    sop_to_series: &mut HashMap<String, String>,
    series_to_study: &mut HashMap<String, String>,
) {
    for series_item in items {
        let Some(series_uid) = read_uid(series_item, Tag(0x0020, 0x000E)) else { continue };
        if let Some(study) = study_uid {
            series_to_study.entry(series_uid.clone()).or_insert_with(|| study.to_owned());
        }
        let Ok(ref_inst_elem) = series_item.element(Tag(0x0008, 0x114A)) else { continue };
        let DicomValue::Sequence(ref_inst_seq) = ref_inst_elem.value() else { continue };
        for inst_item in ref_inst_seq.items() {
            if let Some(sop_uid) = read_uid(inst_item, Tag(0x0008, 0x1155)) {
                sop_to_series.insert(sop_uid, series_uid.clone());
            }
        }
    }
}

/// Build maps from the Common Instance Reference Module of the REG object:
///
/// - `sop_to_series`: SOP Instance UID → Series Instance UID
/// - `series_to_study`: Series Instance UID → Study Instance UID
///
/// Sources:
/// 1. Root-level Referenced Series Sequence (0008,1115) — series in the same study as the REG.
/// 2. Studies Containing Other Referenced Instances Sequence (0008,1200) — each item carries
///    a Study Instance UID (0020,000D) and a nested Referenced Series Sequence.
fn build_reference_maps(
    obj: &DefaultDicomObject,
    reg_study_uid: &str,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut sop_to_series: HashMap<String, String> = HashMap::new();
    let mut series_to_study: HashMap<String, String> = HashMap::new();

    // Same-study references — study UID is the REG object's own study.
    if let Ok(elem) = obj.element(Tag(0x0008, 0x1115)) {
        if let DicomValue::Sequence(seq) = elem.value() {
            scan_ref_series_seq(seq.items(), Some(reg_study_uid), &mut sop_to_series, &mut series_to_study);
        }
    }

    // Cross-study references — study UID is explicit in each (0008,1200) item.
    if let Ok(elem) = obj.element(Tag(0x0008, 0x1200)) {
        if let DicomValue::Sequence(studies_seq) = elem.value() {
            for study_item in studies_seq.items() {
                let study_uid = read_uid(study_item, Tag(0x0020, 0x000D));
                if let Ok(ref_elem) = study_item.element(Tag(0x0008, 0x1115)) {
                    if let DicomValue::Sequence(ref_seq) = ref_elem.value() {
                        scan_ref_series_seq(
                            ref_seq.items(),
                            study_uid.as_deref(),
                            &mut sop_to_series,
                            &mut series_to_study,
                        );
                    }
                }
            }
        }
    }

    (sop_to_series, series_to_study)
}

fn parse_registration_sequence(
    obj: &DefaultDicomObject,
    reg_study_uid: &str,
) -> Result<(RegSeqItem, RegSeqItem, HashMap<String, String>), String> {
    let (sop_to_series, series_to_study) = build_reference_maps(obj, reg_study_uid);

    let reg_elem = obj
        .element(Tag(0x0070, 0x0308))
        .map_err(|_| "No Registration Sequence (0070,0308) found".to_owned())?;

    let DicomValue::Sequence(reg_seq) = reg_elem.value() else {
        return Err("(0070,0308) is not a sequence".to_owned());
    };

    let items = reg_seq.items();
    if items.len() < 2 {
        return Err(format!(
            "Expected ≥ 2 Registration Sequence items, found {}",
            items.len()
        ));
    }

    let item0 = parse_reg_seq_item(&items[0], &sop_to_series)?;
    let item1 = parse_reg_seq_item(&items[1], &sop_to_series)?;

    let (fixed, moving) = if is_identity(&item0.matrix) {
        (item0, item1)
    } else if is_identity(&item1.matrix) {
        (item1, item0)
    } else {
        return Err(
            "Neither Registration Sequence item has an identity matrix; \
             cannot determine fixed/moving assignment"
                .to_owned(),
        );
    };

    Ok((fixed, moving, series_to_study))
}

fn parse_reg_seq_item(
    item: &dicom_object::mem::InMemDicomObject,
    sop_to_series: &HashMap<String, String>,
) -> Result<RegSeqItem, String> {
    // Series UID via Referenced Image Sequence (0008,1140) → SOP Instance UID (0008,1155),
    // then looked up in the root-level Referenced Series Sequence map.
    let series_uid = {
        let ref_elem = item
            .element(Tag(0x0008, 0x1140))
            .map_err(|_| "No Referenced Image Sequence (0008,1140) in reg item".to_owned())?;
        let DicomValue::Sequence(ref_seq) = ref_elem.value() else {
            return Err("(0008,1140) is not a sequence".to_owned());
        };
        let ref_items = ref_seq.items();
        if ref_items.is_empty() {
            return Err("Referenced Image Sequence is empty".to_owned());
        }
        let sop_uid = ref_items[0]
            .element(Tag(0x0008, 0x1155))
            .ok()
            .and_then(|e| {
                let s = e.to_str().unwrap_or_default().trim().to_owned();
                if s.is_empty() { None } else { Some(s) }
            })
            .ok_or_else(|| "No SOP Instance UID (0008,1155) in Referenced Image Sequence".to_owned())?;
        sop_to_series
            .get(&sop_uid)
            .cloned()
            .ok_or_else(|| format!(
                "SOP Instance UID {sop_uid} not found in root-level Referenced Series Sequence"
            ))?
    };

    // Matrix from:
    //   Matrix Registration Sequence (0070,0309)
    //     → Frame of Reference Transformation Matrix Type (0070,030C)  [must be RIGID]
    //     → Matrix Sequence (0070,030A)
    //         → Frame of Reference Transformation Matrix (0070,030B)
    let matrix = {
        let mat_reg_seq_elem = item
            .element(Tag(0x0070, 0x0309))
            .map_err(|_| "No Matrix Registration Sequence (0070,0309)".to_owned())?;
        let DicomValue::Sequence(mat_reg_seq) = mat_reg_seq_elem.value() else {
            return Err("(0070,0309) is not a sequence".to_owned());
        };
        let mat_reg_items = mat_reg_seq.items();
        if mat_reg_items.is_empty() {
            return Err("Matrix Registration Sequence is empty".to_owned());
        }
        let mat_reg_item = &mat_reg_items[0];

        // Check that the transformation type is RIGID.
        let matrix_type = mat_reg_item
            .element(Tag(0x0070, 0x030C))
            .ok()
            .and_then(|e| {
                let s = e.to_str().unwrap_or_default().trim().to_owned();
                if s.is_empty() { None } else { Some(s) }
            });
        if let Some(ref t) = matrix_type {
            if t != "RIGID" {
                return Err(format!(
                    "Unsupported Frame of Reference Transformation Matrix Type: {t} (only RIGID is supported)"
                ));
            }
        }

        // Matrix Sequence (0070,030A) contains the actual matrix items.
        let mat_seq_elem = mat_reg_item
            .element(Tag(0x0070, 0x030A))
            .map_err(|_| "No Matrix Sequence (0070,030A)".to_owned())?;
        let DicomValue::Sequence(mat_seq) = mat_seq_elem.value() else {
            return Err("(0070,030A) is not a sequence".to_owned());
        };
        let mat_items = mat_seq.items();
        if mat_items.is_empty() {
            return Err("Matrix Sequence (0070,030A) is empty".to_owned());
        }

        // Frame of Reference Transformation Matrix (0070,030B) — 16 DS values.
        let mat_elem = mat_items[0]
            .element(Tag(0x3006, 0x00C6))
            .map_err(|_| "No Frame of Reference Transformation Matrix (0006,00C6)".to_owned())?;

        let raw = mat_elem.to_str().unwrap_or_default().into_owned();
        let vals: Vec<f32> = raw
            .split('\\')
            .filter_map(|s| s.trim().parse::<f32>().ok())
            .collect();
        if vals.len() < 16 {
            return Err(format!(
                "Expected 16 matrix values, found {}",
                vals.len()
            ));
        }
        let mut m = [[0.0f32; 4]; 4];
        for i in 0..4 {
            for j in 0..4 {
                m[i][j] = vals[i * 4 + j];
            }
        }
        m
    };

    Ok(RegSeqItem { series_uid, matrix })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn is_identity(m: &[[f32; 4]; 4]) -> bool {
    let eps = 1e-4f32;
    for i in 0..4 {
        for j in 0..4 {
            let expected = if i == j { 1.0 } else { 0.0 };
            if (m[i][j] - expected).abs() > eps {
                return false;
            }
        }
    }
    true
}

/// Search all loaded patients for the study that contains `series_uid`.
fn find_study_uid_for_series(series_uid: &str, patients: &[Patient]) -> Option<String> {
    for patient in patients {
        for study in &patient.studies {
            for series in &study.series {
                if series.series_instance_uid == series_uid {
                    return Some(study.study_instance_uid.clone());
                }
            }
        }
    }
    None
}

/// Simple auto-window from the first slice of a volume.
fn auto_window_from_volume(vol: &ImageVolume) -> (f64, f64) {
    if vol.n_slices() == 0 {
        return (128.0, 256.0);
    }
    let slice = vol.axial_slice(vol.n_slices() / 2);
    let (mut min, mut max) = (f32::INFINITY, f32::NEG_INFINITY);
    for &v in slice.iter() {
        if v < min { min = v; }
        if v > max { max = v; }
    }
    if min.is_infinite() || max.is_infinite() || min >= max {
        return (128.0, 256.0);
    }
    (((min + max) / 2.0) as f64, (max - min) as f64)
}

/// General 4×4 matrix inversion.
pub(super) fn invert_4x4(m: &[[f32; 4]; 4]) -> Option<[[f32; 4]; 4]> {
    let a = m;

    let s0 = a[0][0] * a[1][1] - a[1][0] * a[0][1];
    let s1 = a[0][0] * a[1][2] - a[1][0] * a[0][2];
    let s2 = a[0][0] * a[1][3] - a[1][0] * a[0][3];
    let s3 = a[0][1] * a[1][2] - a[1][1] * a[0][2];
    let s4 = a[0][1] * a[1][3] - a[1][1] * a[0][3];
    let s5 = a[0][2] * a[1][3] - a[1][2] * a[0][3];

    let c5 = a[2][2] * a[3][3] - a[3][2] * a[2][3];
    let c4 = a[2][1] * a[3][3] - a[3][1] * a[2][3];
    let c3 = a[2][1] * a[3][2] - a[3][1] * a[2][2];
    let c2 = a[2][0] * a[3][3] - a[3][0] * a[2][3];
    let c1 = a[2][0] * a[3][2] - a[3][0] * a[2][2];
    let c0 = a[2][0] * a[3][1] - a[3][0] * a[2][1];

    let det =
        s0 * c5 - s1 * c4 + s2 * c3 + s3 * c2 - s4 * c1 + s5 * c0;
    if det.abs() < 1e-10 {
        return None;
    }
    let d = 1.0 / det;

    let mut b = [[0.0f32; 4]; 4];
    b[0][0] = ( a[1][1]*c5 - a[1][2]*c4 + a[1][3]*c3) * d;
    b[0][1] = (-a[0][1]*c5 + a[0][2]*c4 - a[0][3]*c3) * d;
    b[0][2] = ( a[3][1]*s5 - a[3][2]*s4 + a[3][3]*s3) * d;
    b[0][3] = (-a[2][1]*s5 + a[2][2]*s4 - a[2][3]*s3) * d;

    b[1][0] = (-a[1][0]*c5 + a[1][2]*c2 - a[1][3]*c1) * d;
    b[1][1] = ( a[0][0]*c5 - a[0][2]*c2 + a[0][3]*c1) * d;
    b[1][2] = (-a[3][0]*s5 + a[3][2]*s2 - a[3][3]*s1) * d;
    b[1][3] = ( a[2][0]*s5 - a[2][2]*s2 + a[2][3]*s1) * d;

    b[2][0] = ( a[1][0]*c4 - a[1][1]*c2 + a[1][3]*c0) * d;
    b[2][1] = (-a[0][0]*c4 + a[0][1]*c2 - a[0][3]*c0) * d;
    b[2][2] = ( a[3][0]*s4 - a[3][1]*s2 + a[3][3]*s0) * d;
    b[2][3] = (-a[2][0]*s4 + a[2][1]*s2 - a[2][3]*s0) * d;

    b[3][0] = (-a[1][0]*c3 + a[1][1]*c1 - a[1][2]*c0) * d;
    b[3][1] = ( a[0][0]*c3 - a[0][1]*c1 + a[0][2]*c0) * d;
    b[3][2] = (-a[3][0]*s3 + a[3][1]*s1 - a[3][2]*s0) * d;
    b[3][3] = ( a[2][0]*s3 - a[2][1]*s1 + a[2][2]*s0) * d;

    Some(b)
}
