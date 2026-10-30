use crate::app::types::TabId;
use log::error;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::{Mutex, mpsc};

use dicom_core::DicomValue;
use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use dicom_pixeldata::PixelDecoder;

use crate::backend::{DicomBackend, Patient};
use crate::model::matrix4::{invert_4x4, is_identity};
use crate::model::{ImageVolume, RawFrame, RegMapping};

use super::deformable_reg::{parse_deformable, series_outside};
use super::types::TaskResult;

const SOP_REG_DEFORMABLE: &str = "1.2.840.10008.5.1.4.1.1.66.3";

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Parse a Spatial Registration instance, then load the secondary series.
///
/// 1. Sends [`TaskResult::RegParsed`] immediately after parsing the REG DICOM
///    so the task handler can kick off the primary series loading in parallel.
/// 2. Loads and spatially sorts the secondary series in this thread.
/// 3. Sends [`TaskResult::RegSecondaryVolumeReady`] when done.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_registration(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    patients: Vec<Patient>,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    if let Err(e) = do_load(
        backend,
        &study_uid,
        &series_uid,
        &sop_uid,
        &sop_class_uid,
        &patients,
        tab_id,
        &tx,
        &ctx,
    ) {
        let _ = tx.send(TaskResult::RegViewerError { tab_id, error: e });
        ctx.request_repaint();
    }
}

// ---------------------------------------------------------------------------
// Internal types
// ---------------------------------------------------------------------------

/// One decoded instance with spatial metadata.
struct RegInstanceResult {
    frames: Vec<RawFrame>,
    spacing_mm: Option<(f32, f32, f32)>,
    image_position: Option<[f32; 3]>,
    image_orientation: Option<[f32; 6]>,
    modality: Option<String>,
    frame_of_reference_uid: Option<String>,
}

/// Parsed item from the DICOM Registration Sequence.
struct RegSeqItem {
    series_uid: String,
    matrix: [[f32; 4]; 4],
}

// ---------------------------------------------------------------------------
// Main loading logic
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn do_load(
    backend: Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
    patients: &[Patient],
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Result<(), String> {
    // 1 – Fetch the REG DICOM object.
    let reg_obj = backend
        .get_instance_object(study_uid, series_uid, sop_uid, sop_class_uid)
        .map_err(|e| format!("Failed to retrieve REG instance: {e}"))?;

    let class = match read_uid(&reg_obj, Tag(0x0008, 0x0016)) {
        Some(c) => c,
        None => sop_class_uid.to_owned(),
    };
    if class == SOP_REG_DEFORMABLE {
        return do_load_deformable(backend, reg_obj, study_uid, patients, tab_id, tx, ctx);
    }

    // 2 – Parse the Registration Sequence.
    let (primary_item, secondary_item, series_to_study) =
        parse_registration_sequence(&reg_obj, study_uid)?;

    // 3 – Resolve study UIDs for both referenced series.
    let primary_study_uid = find_study_uid_for_series(&primary_item.series_uid, patients)
        .or_else(|| series_to_study.get(&primary_item.series_uid).cloned())
        .unwrap_or_else(|| study_uid.to_owned());
    let secondary_study_uid = find_study_uid_for_series(&secondary_item.series_uid, patients)
        .or_else(|| series_to_study.get(&secondary_item.series_uid).cloned())
        .unwrap_or_else(|| study_uid.to_owned());

    // 4 – Invert the matrix (secondary→primary becomes primary→secondary).
    let reg_matrix = secondary_item.matrix;
    let reg_matrix_inv = invert_4x4(&reg_matrix)
        .ok_or_else(|| "Registration matrix is singular; cannot invert".to_owned())?;

    drop(reg_obj);

    // 5–8 – Primary via the MPR pipeline, secondary here.
    load_both_sides(
        backend,
        primary_item.series_uid,
        primary_study_uid,
        "secondary",
        &secondary_item.series_uid,
        &secondary_study_uid,
        RegMapping::Rigid {
            fwd: reg_matrix,
            inv: reg_matrix_inv,
        },
        tab_id,
        tx,
        ctx,
    )
}

/// Deformable Spatial Registration (…66.3, plan-51): the *Registered* image
/// set is the primary, the *Source* set the secondary, mapped through the
/// deformation field instead of a matrix.
#[allow(clippy::too_many_arguments)]
fn do_load_deformable(
    backend: Arc<dyn DicomBackend>,
    reg_obj: DefaultDicomObject,
    study_uid: &str,
    patients: &[Patient],
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Result<(), String> {
    let parsed = parse_deformable(&reg_obj)?;
    let (sop_to_series, series_to_study) = build_reference_maps(&reg_obj, study_uid);
    // The field is parsed; the object (and its copy of the vectors) can go.
    drop(reg_obj);

    let first_series = |sops: &[String]| sops.iter().find_map(|s| sop_to_series.get(s)).cloned();
    let outside = |other: Option<&String>| {
        series_outside(
            &sop_to_series,
            other.map(std::slice::from_ref).unwrap_or_default(),
        )
        .and_then(|v| v.into_iter().next())
    };
    let mut registered = first_series(&parsed.registered.sop_uids);
    let mut source = first_series(&parsed.source.sop_uids);
    // An item without image references (DRRO allows it): the series the REG
    // references outside the other side.
    if source.is_none() {
        source = outside(registered.as_ref());
    }
    if registered.is_none() {
        registered = outside(source.as_ref());
    }
    let Some(source) = source else {
        return Err(
            "The Source side of this deformable registration references no loadable \
             images (frame-only Source, e.g. an atlas); nothing can be warped"
                .to_owned(),
        );
    };
    let Some(registered) = registered else {
        return Err(
            "The Registered side of this deformable registration references no \
             loadable images"
                .to_owned(),
        );
    };
    let study_of = |series: &str| {
        find_study_uid_for_series(series, patients)
            .or_else(|| series_to_study.get(series).cloned())
            .unwrap_or_else(|| study_uid.to_owned())
    };
    let registered_study = study_of(&registered);
    let source_study = study_of(&source);

    let info = parsed.info;
    log::info!(
        "[reg_worker] deformable REG: registered {registered}, source {source}, grid {:?}, \
         |Δ| max {:.2} mm, {} warning(s)",
        info.grid.dims,
        info.stats.max_mm,
        info.warnings.len()
    );
    load_both_sides(
        backend,
        registered,
        registered_study,
        "Source",
        &source,
        &source_study,
        RegMapping::Deformable(Arc::new(parsed.mapping), Arc::new(info)),
        tab_id,
        tx,
        ctx,
    )
}

/// Hand the primary series to the MPR pipeline (`RegParsed`), then load the
/// secondary here and send it with the mapping.
#[allow(clippy::too_many_arguments)]
fn load_both_sides(
    backend: Arc<dyn DicomBackend>,
    primary_series_uid: String,
    primary_study_uid: String,
    secondary_label: &str,
    secondary_series_uid: &str,
    secondary_study_uid: &str,
    mapping: RegMapping,
    tab_id: TabId,
    tx: &mpsc::Sender<TaskResult>,
    ctx: &egui::Context,
) -> Result<(), String> {
    // Report that parsing is done; primary series loading is now possible.
    let _ = tx.send(TaskResult::RegParsed {
        tab_id,
        backend: Arc::clone(&backend),
        primary_series_uid,
        primary_study_uid,
    });
    ctx.request_repaint();

    // Load the secondary series (while the primary loads in parallel via the MPR pipeline).
    let _ = tx.send(TaskResult::RegViewerStatus {
        tab_id,
        message: format!("Loading {} series…", secondary_label.to_lowercase()),
    });
    ctx.request_repaint();

    let secondary_instances = decode_reg_series(
        Arc::clone(&backend),
        secondary_study_uid,
        secondary_series_uid,
    )?;

    // Build the secondary volume with correct spatial sorting.
    let (secondary_volume, secondary_iop) =
        build_reg_volume_spatial(secondary_label, secondary_instances)?;

    let (wc, ww) = auto_window_from_volume(&secondary_volume);

    let _ = tx.send(TaskResult::RegSecondaryVolumeReady {
        tab_id,
        volume: secondary_volume,
        iop: secondary_iop,
        mapping,
        wc,
        ww,
    });
    ctx.request_repaint();

    Ok(())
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

    let (result_tx, result_rx) = mpsc::channel::<Result<RegInstanceResult, String>>();

    // Spawn decode workers.
    for _ in 0..4usize {
        let rx = Arc::clone(&obj_rx);
        let tx = result_tx.clone();
        std::thread::spawn(move || {
            loop {
                let obj = { rx.lock().unwrap().recv() };
                match obj {
                    Ok(o) => {
                        let _ = tx.send(decode_reg_instance(o));
                    }
                    Err(_) => return,
                }
            }
        });
    }
    drop(result_tx);

    // Retrieval thread.
    let retrieval = {
        let backend_r = Arc::clone(&backend);
        let study = study_uid.to_owned();
        let series = series_uid.to_owned();
        std::thread::spawn(move || {
            let result = backend_r.get_series_objects(&study, &series, &mut |obj| {
                let _ = obj_tx.send(obj);
            });
            if let Err(e) = &result {
                error!("REG series retrieval error: {e}");
            }
            result
        })
    };

    let instances: Vec<RegInstanceResult> =
        result_rx.into_iter().collect::<Result<Vec<_>, String>>()?;

    // Nothing arrived: report why instead of an unexplained empty series.
    if instances.is_empty() {
        return Err(match retrieval.join() {
            Ok(Err(e)) => format!("Could not retrieve series {series_uid}: {e}"),
            _ => format!("Series {series_uid} returned no instances."),
        });
    }

    Ok(instances)
}

fn decode_reg_instance(obj: DefaultDicomObject) -> Result<RegInstanceResult, String> {
    if obj
        .element_opt(Tag(0x7FE0, 0x0010))
        .ok()
        .flatten()
        .is_none()
    {
        return Err("Instance has no pixel data".to_owned());
    }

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

    // ImagePositionPatient (0020,0032)
    let image_position: Option<[f32; 3]> = obj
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

    // ImageOrientationPatient (0020,0037)
    let image_orientation: Option<[f32; 6]> = obj
        .element_opt(Tag(0x0020, 0x0037))
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let vals: Vec<f32> = v.iter().filter_map(|s| s.trim().parse().ok()).collect();
            if vals.len() >= 6 {
                Some([vals[0], vals[1], vals[2], vals[3], vals[4], vals[5]])
            } else {
                None
            }
        });

    // PixelSpacing (0028,0030)
    let pixel_spacing = obj
        .element_opt(Tag(0x0028, 0x0030))
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok());
    let (row_spacing, col_spacing) = pixel_spacing
        .and_then(|v| {
            let r = v.first()?.trim().parse::<f32>().ok()?;
            let c = v.get(1)?.trim().parse::<f32>().ok()?;
            Some((r, c))
        })
        .unwrap_or((1.0, 1.0));

    let slice_thickness = obj
        .element_opt(Tag(0x0018, 0x0050))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .map(|v| v as f32)
        .unwrap_or(1.0);
    // A magnitude: some scanners write a negative spacing (see series_worker).
    let dz = obj
        .element_opt(Tag(0x0018, 0x0088))
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .map(|v| v.abs() as f32)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(slice_thickness);

    // Decode pixel data.
    let decoded = obj
        .decode_pixel_data()
        .map_err(|e| format!("Pixel decode error: {e}"))?;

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
            .map_err(|e| format!("Frame {frame_idx} error: {e}"))?
            .to_vec();

        let frame = if photometric.contains("RGB") || photometric.contains("YBR") {
            RawFrame::Rgb {
                rgba: raw
                    .chunks(3)
                    .flat_map(|px| {
                        let (r, g, b) = if px.len() >= 3 {
                            (px[0], px[1], px[2])
                        } else {
                            (0, 0, 0)
                        };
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
                // The REG path keeps geometry at instance level
                // (`RegInstanceResult`), so the frames carry none of their own.
                image_position: None,
                image_orientation: None,
                pixel_spacing_mm: None,
            }
        };
        frames.push(frame);
    }

    let _ = window; // extracted but not used now that volumes go through the auto-window path

    // DICOM Modality (0008,0060) so the secondary volume self-describes when
    // it eventually reaches MprViewer::apply_volume.
    let modality = obj
        .element_opt(Tag(0x0008, 0x0060))
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok().map(|s| s.trim().to_ascii_uppercase()))
        .filter(|s| !s.is_empty());

    // FrameOfReferenceUID (0020,0052) — needed to place this series in a
    // registration graph relative to other image sets.
    let frame_of_reference_uid = obj
        .element_opt(Tag(0x0020, 0x0052))
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok().map(|s| s.trim().to_owned()))
        .filter(|s| !s.is_empty());

    Ok(RegInstanceResult {
        frames,
        spacing_mm: Some((dz, row_spacing, col_spacing)),
        image_position,
        image_orientation,
        modality,
        frame_of_reference_uid,
    })
}

// ---------------------------------------------------------------------------
// Volume assembly with spatial sorting
// ---------------------------------------------------------------------------

/// Build an `ImageVolume` from decoded instances, sorting slices spatially
/// (by IPP · slice-normal) rather than by instance number.
///
/// Returns `(volume, iop)` where `iop` is the ImageOrientationPatient of the series.
fn build_reg_volume_spatial(
    label: &str,
    instances: Vec<RegInstanceResult>,
) -> Result<(ImageVolume, [f32; 6]), String> {
    if instances.is_empty() {
        return Err(format!(
            "Could not build {label} volume: no instances were decoded"
        ));
    }

    let iop = instances
        .iter()
        .find_map(|r| r.image_orientation)
        .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    let spacing_mm = instances
        .iter()
        .find_map(|r| r.spacing_mm)
        .unwrap_or((1.0, 1.0, 1.0));

    // Collect all frames with their IPPs.
    let mut frames_with_ipp: Vec<(RawFrame, [f32; 3])> = Vec::new();
    for (inst_idx, inst) in instances.iter().enumerate() {
        for (fi, frame) in inst.frames.iter().enumerate() {
            let ipp = inst
                .image_position
                .unwrap_or([0.0, 0.0, (inst_idx * 1000 + fi) as f32]);
            frames_with_ipp.push((frame.clone(), ipp));
        }
    }

    if frames_with_ipp.is_empty() {
        return Err(format!(
            "Could not build {label} volume: instances decoded but contained no frames",
        ));
    }

    // Slice normal = cross(col_dir, row_dir).
    let normal = [
        iop[1] * iop[5] - iop[2] * iop[4],
        iop[2] * iop[3] - iop[0] * iop[5],
        iop[0] * iop[4] - iop[1] * iop[3],
    ];

    // Sort spatially: ascending IPP · normal (inferior → superior).
    frames_with_ipp.sort_by(|(_, a), (_, b)| {
        let ta = a[0] * normal[0] + a[1] * normal[1] + a[2] * normal[2];
        let tb = b[0] * normal[0] + b[1] * normal[1] + b[2] * normal[2];
        ta.partial_cmp(&tb).unwrap_or(std::cmp::Ordering::Equal)
    });

    // Origin = IPP of the first (spatially lowest) slice.
    let origin = frames_with_ipp[0].1;

    // Validate: only grayscale frames with consistent dimensions.
    let (ref_rows, ref_cols) = frames_with_ipp[0].0.dims();
    for (i, (frame, _)) in frames_with_ipp.iter().enumerate() {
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

    let frames: Vec<RawFrame> = frames_with_ipp.into_iter().map(|(f, _)| f).collect();

    let modality = instances.iter().find_map(|r| r.modality.clone());

    let mut volume = ImageVolume::build(
        &frames,
        Some(spacing_mm),
        Some(origin),
        Some(iop),
        modality,
        |_| {},
    )
    .ok_or_else(|| {
        format!("Could not build {label} volume: ImageVolume::build failed unexpectedly")
    })?;
    if crate::config::AppSettings::load_or_default().fill_single_slice_gaps {
        volume.fill_single_slice_gaps();
    }

    Ok((volume, iop))
}

// ---------------------------------------------------------------------------
// Shared image-set volume builder (reused by the KOS multi-image viewer)
// ---------------------------------------------------------------------------

/// A fully-built image series volume plus the metadata needed to place it in a
/// registration graph and display it.
pub(super) struct SeriesVolume {
    pub volume: ImageVolume,
    pub iop: [f32; 6],
    pub frame_of_reference_uid: Option<String>,
    pub wc: f64,
    pub ww: f64,
}

/// Fetch, spatially sort, and build an [`ImageVolume`] for one image series,
/// capturing its Frame of Reference UID and an auto window/level. Shares the
/// same decode + spatial-sort path as the registration secondary series.
pub(super) fn build_series_volume(
    backend: Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
) -> Result<SeriesVolume, String> {
    let instances = decode_reg_series(backend, study_uid, series_uid)?;
    let frame_of_reference_uid = instances
        .iter()
        .find_map(|r| r.frame_of_reference_uid.clone());
    let (volume, iop) = build_reg_volume_spatial("image set", instances)?;
    let (wc, ww) = auto_window_from_volume(&volume);
    Ok(SeriesVolume {
        volume,
        iop,
        frame_of_reference_uid,
        wc,
        ww,
    })
}

// ---------------------------------------------------------------------------
// REG sequence parsing
// ---------------------------------------------------------------------------

/// Read a trimmed, non-empty UID string from `tag` in `item`. Returns `None` if absent or empty.
fn read_uid(item: &dicom_object::mem::InMemDicomObject, tag: Tag) -> Option<String> {
    let s = item
        .element(tag)
        .ok()?
        .to_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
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
        let Some(series_uid) = read_uid(series_item, Tag(0x0020, 0x000E)) else {
            continue;
        };
        if let Some(study) = study_uid {
            series_to_study
                .entry(series_uid.clone())
                .or_insert_with(|| study.to_owned());
        }
        let Ok(ref_inst_elem) = series_item.element(Tag(0x0008, 0x114A)) else {
            continue;
        };
        let DicomValue::Sequence(ref_inst_seq) = ref_inst_elem.value() else {
            continue;
        };
        for inst_item in ref_inst_seq.items() {
            if let Some(sop_uid) = read_uid(inst_item, Tag(0x0008, 0x1155)) {
                sop_to_series.insert(sop_uid, series_uid.clone());
            }
        }
    }
}

/// SOP → series and series → study maps from a REG's top-level Referenced
/// Series Sequence and Studies Containing Other Referenced Instances Sequence.
/// Also used by the Series Overview's registration scan (plan-44).
pub(in crate::app) fn build_reference_maps(
    obj: &dicom_object::mem::InMemDicomObject,
    reg_study_uid: &str,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut sop_to_series: HashMap<String, String> = HashMap::new();
    let mut series_to_study: HashMap<String, String> = HashMap::new();

    // Same-study references — study UID is the REG object's own study.
    if let Ok(elem) = obj.element(Tag(0x0008, 0x1115))
        && let DicomValue::Sequence(seq) = elem.value()
    {
        scan_ref_series_seq(
            seq.items(),
            Some(reg_study_uid),
            &mut sop_to_series,
            &mut series_to_study,
        );
    }

    // Cross-study references — study UID is explicit in each (0008,1200) item.
    if let Ok(elem) = obj.element(Tag(0x0008, 0x1200))
        && let DicomValue::Sequence(studies_seq) = elem.value()
    {
        for study_item in studies_seq.items() {
            let study_uid = read_uid(study_item, Tag(0x0020, 0x000D));
            if let Ok(ref_elem) = study_item.element(Tag(0x0008, 0x1115))
                && let DicomValue::Sequence(ref_seq) = ref_elem.value()
            {
                scan_ref_series_seq(
                    ref_seq.items(),
                    study_uid.as_deref(),
                    &mut sop_to_series,
                    &mut series_to_study,
                );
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

    // The item with the identity matrix is the primary (shares the REG's frame of reference).
    let (primary, secondary) = if is_identity(&item0.matrix) {
        (item0, item1)
    } else if is_identity(&item1.matrix) {
        (item1, item0)
    } else {
        return Err(
            "Neither Registration Sequence item has an identity matrix; \
             cannot determine primary/secondary assignment"
                .to_owned(),
        );
    };

    Ok((primary, secondary, series_to_study))
}

fn parse_reg_seq_item(
    item: &dicom_object::mem::InMemDicomObject,
    sop_to_series: &HashMap<String, String>,
) -> Result<RegSeqItem, String> {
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
            .ok_or_else(|| {
                "No SOP Instance UID (0008,1155) in Referenced Image Sequence".to_owned()
            })?;
        sop_to_series.get(&sop_uid).cloned().ok_or_else(|| {
            format!("SOP Instance UID {sop_uid} not found in root-level Referenced Series Sequence")
        })?
    };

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

        let matrix_type = mat_reg_item
            .element(Tag(0x0070, 0x030C))
            .ok()
            .and_then(|e| {
                let s = e.to_str().unwrap_or_default().trim().to_owned();
                if s.is_empty() { None } else { Some(s) }
            });
        if let Some(ref t) = matrix_type
            && t != "RIGID"
        {
            return Err(format!(
                "Unsupported Frame of Reference Transformation Matrix Type: {t} (only RIGID is supported)"
            ));
        }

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

        let mat_elem = mat_items[0]
            .element(Tag(0x3006, 0x00C6))
            .map_err(|_| "No Frame of Reference Transformation Matrix (0006,00C6)".to_owned())?;

        let raw = mat_elem.to_str().unwrap_or_default().into_owned();
        let vals: Vec<f32> = raw
            .split('\\')
            .filter_map(|s| s.trim().parse::<f32>().ok())
            .collect();
        if vals.len() < 16 {
            return Err(format!("Expected 16 matrix values, found {}", vals.len()));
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

fn auto_window_from_volume(vol: &ImageVolume) -> (f64, f64) {
    if vol.n_slices() == 0 {
        return (128.0, 256.0);
    }
    let slice = vol.axial_slice(vol.n_slices() / 2);
    let (mut min, mut max) = (f32::INFINITY, f32::NEG_INFINITY);
    for &v in slice.iter() {
        if v < min {
            min = v;
        }
        if v > max {
            max = v;
        }
    }
    if min.is_infinite() || max.is_infinite() || min >= max {
        return (128.0, 256.0);
    }
    (((min + max) / 2.0) as f64, (max - min) as f64)
}
