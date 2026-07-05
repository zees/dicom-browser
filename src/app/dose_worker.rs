use std::sync::{Arc, mpsc};

use dicom_core::Tag;
use ndarray::Array3;

use crate::backend::DicomBackend;
use crate::model::{Colormap, DoseColorStop, ImageVolume, OverlayLayer};

use egui::Color32;

use super::types::TaskResult;

// ── DICOM tags ────────────────────────────────────────────────────────────────
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLS: Tag = Tag(0x0028, 0x0011);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_SPACING: Tag = Tag(0x0028, 0x0030);
const TAG_IMAGE_POSITION: Tag = Tag(0x0020, 0x0032);
const TAG_IMAGE_ORIENTATION: Tag = Tag(0x0020, 0x0037);
const TAG_DOSE_GRID_SCALING: Tag = Tag(0x3004, 0x000E);
const TAG_GRID_FRAME_OFFSET_VEC: Tag = Tag(0x3004, 0x000C);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_DOSE_COMMENT: Tag = Tag(0x3004, 0x0006);

// ── Public entry points ───────────────────────────────────────────────────────

/// Load an RT Dose instance and send its pixel grid as a `DoseOverlayReady`
/// result for the given MPR viewer tab.
///
/// Runs entirely on the calling thread; meant to be spawned with
/// `std::thread::spawn` in parallel with the RTSTRUCT loading thread.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_dose_overlay(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    match decode_dose(&backend, &study_uid, &series_uid, &sop_uid, &sop_class_uid) {
        Ok((volume, iop, max_dose, label, dose_comment)) => {
            let max = max_dose.max(1.0);
            let display_range = (0.1 * max, max);
            let dose_stops = default_dose_stops(max);
            let overlay = Box::new(OverlayLayer {
                label,
                volume: Arc::new(volume),
                iop,
                colormap: Colormap::Wash,
                alpha: 0.7,
                display_range,
                visible: true,
                dose_stops,
            });
            let _ = tx.send(TaskResult::DoseOverlayReady {
                tab_idx,
                overlay,
                dose_comment,
            });
        }
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_idx,
                error: format!("RT Dose load failed: {e}"),
            });
        }
    }
    ctx.request_repaint();
}

/// Load an RT Dose instance as the **primary** MPR volume (dose-only bundle,
/// no referenced RTSTRUCT available).  Sends the standard
/// `SeriesViewerSpacing` / `SeriesViewerIop` / `MprVolumeReady` results so
/// the existing MPR pipeline handles it without special-casing.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_dose_as_primary(
    backend: Arc<dyn DicomBackend>,
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
    tab_idx: usize,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
) {
    match decode_dose(&backend, &study_uid, &series_uid, &sop_uid, &sop_class_uid) {
        Ok((volume, iop, max_dose, _label, dose_comment)) => {
            let spacing = volume.spacing;
            let _ = tx.send(TaskResult::SeriesViewerSpacing {
                tab_idx,
                spacing_mm: spacing,
            });
            let _ = tx.send(TaskResult::SeriesViewerIop { tab_idx, iop });
            let wc = (max_dose / 2.0) as f64;
            let ww = max_dose.max(1.0) as f64;
            let _ = tx.send(TaskResult::SeriesViewerWl { tab_idx, wc, ww });
            let _ = tx.send(TaskResult::MprVolumeReady { tab_idx, volume });
            if !dose_comment.is_empty() {
                let _ = tx.send(TaskResult::RtTabLabel {
                    tab_idx,
                    label: dose_comment,
                });
            }
        }
        Err(e) => {
            let _ = tx.send(TaskResult::SeriesViewerError {
                tab_idx,
                error: format!("RT Dose load failed: {e}"),
            });
        }
    }
    ctx.request_repaint();
}

// ── Dose stop defaults ────────────────────────────────────────────────────────

fn default_dose_stops(max_gy: f32) -> Vec<DoseColorStop> {
    [
        (0.10, Color32::from_rgb(0, 0, 139)),     // dark blue
        (0.28, Color32::from_rgb(0, 128, 0)),     // dark green
        (0.46, Color32::from_rgb(144, 238, 144)), // light green
        (0.64, Color32::from_rgb(255, 255, 0)),   // yellow
        (0.82, Color32::from_rgb(255, 140, 0)),   // orange
        (1.00, Color32::from_rgb(139, 0, 0)),     // dark red
    ]
    .iter()
    .map(|&(frac, color)| DoseColorStop {
        dose_gy: frac * max_gy,
        color,
    })
    .collect()
}

// ── Internal decoder ──────────────────────────────────────────────────────────

/// Decode an RT Dose DICOM object into an `ImageVolume` plus spatial metadata.
///
/// Returns `(volume, iop, max_dose_gy, label)`.
fn decode_dose(
    backend: &Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
) -> Result<(ImageVolume, [f32; 6], f32, String, String), String> {
    let obj = backend
        .get_instance_object(study_uid, series_uid, sop_uid, sop_class_uid)
        .map_err(|e| format!("Could not retrieve RT Dose: {e}"))?;

    // ── Geometry tags ─────────────────────────────────────────────────────────
    let rows = obj
        .element_opt(TAG_ROWS)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .ok_or("Missing Rows tag")? as usize;
    let cols = obj
        .element_opt(TAG_COLS)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .ok_or("Missing Columns tag")? as usize;
    let nframes = obj
        .element_opt(TAG_NUMBER_OF_FRAMES)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .unwrap_or(1) as usize;
    let bits = obj
        .element_opt(TAG_BITS_ALLOCATED)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u16>().ok())
        .unwrap_or(32);

    let iop: [f32; 6] = obj
        .element_opt(TAG_IMAGE_ORIENTATION)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            Some([
                v.first()?.trim().parse().ok()?,
                v.get(1)?.trim().parse().ok()?,
                v.get(2)?.trim().parse().ok()?,
                v.get(3)?.trim().parse().ok()?,
                v.get(4)?.trim().parse().ok()?,
                v.get(5)?.trim().parse().ok()?,
            ])
        })
        .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    let origin: [f32; 3] = obj
        .element_opt(TAG_IMAGE_POSITION)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let x = v.first()?.trim().parse().ok()?;
            let y = v.get(1)?.trim().parse().ok()?;
            let z = v.get(2)?.trim().parse().ok()?;
            Some([x, y, z])
        })
        .unwrap_or([0.0, 0.0, 0.0]);

    let (row_sp, col_sp) = obj
        .element_opt(TAG_PIXEL_SPACING)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .and_then(|v| {
            let r = v.first()?.trim().parse::<f32>().ok()?;
            let c = v.get(1)?.trim().parse::<f32>().ok()?;
            Some((r, c))
        })
        .unwrap_or((1.0, 1.0));

    // GridFrameOffsetVector: per-frame offsets along the dose-grid normal (mm).
    let offsets: Vec<f32> = obj
        .element_opt(TAG_GRID_FRAME_OFFSET_VEC)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .map(|v| {
            v.iter()
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect()
        })
        .unwrap_or_default();

    // Slice spacing: difference between consecutive offsets (uniform grid assumed).
    let slice_sp = if offsets.len() >= 2 {
        (offsets[1] - offsets[0]).abs()
    } else {
        1.0
    };
    let spacing = (slice_sp, row_sp, col_sp);

    // DoseGridScaling: stored integer → Gy.
    let scaling = obj
        .element_opt(TAG_DOSE_GRID_SCALING)
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(1.0) as f32;

    let dose_comment = obj
        .element_opt(TAG_DOSE_COMMENT)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let label = if dose_comment.is_empty() {
        "RT Dose".to_owned()
    } else {
        dose_comment.clone()
    };

    // ── Pixel data ────────────────────────────────────────────────────────────
    let px_bytes = obj
        .element_opt(TAG_PIXEL_DATA)
        .ok()
        .flatten()
        .ok_or("Missing PixelData tag")?
        .to_bytes()
        .map_err(|e| format!("Could not read pixel data: {e}"))?
        .to_vec();

    let frame_len = rows * cols;
    if px_bytes.len() < nframes * frame_len * (bits as usize / 8) {
        return Err(format!(
            "Pixel data too short: got {} bytes, need {} ({}×{}×{}×{}B)",
            px_bytes.len(),
            nframes * frame_len * (bits as usize / 8),
            nframes,
            rows,
            cols,
            bits / 8,
        ));
    }

    let mut data = Array3::<f32>::zeros([nframes, rows, cols]);
    let mut max_dose: f32 = 0.0;

    match bits {
        32 => {
            for z in 0..nframes {
                for pixel_idx in 0..frame_len {
                    let byte_off = (z * frame_len + pixel_idx) * 4;
                    let raw = u32::from_le_bytes([
                        px_bytes[byte_off],
                        px_bytes[byte_off + 1],
                        px_bytes[byte_off + 2],
                        px_bytes[byte_off + 3],
                    ]);
                    let val = raw as f32 * scaling;
                    data[[z, pixel_idx / cols, pixel_idx % cols]] = val;
                    if val > max_dose {
                        max_dose = val;
                    }
                }
            }
        }
        16 => {
            for z in 0..nframes {
                for pixel_idx in 0..frame_len {
                    let byte_off = (z * frame_len + pixel_idx) * 2;
                    let raw = u16::from_le_bytes([px_bytes[byte_off], px_bytes[byte_off + 1]]);
                    let val = raw as f32 * scaling;
                    data[[z, pixel_idx / cols, pixel_idx % cols]] = val;
                    if val > max_dose {
                        max_dose = val;
                    }
                }
            }
        }
        _ => return Err(format!("Unsupported BitsAllocated for RT Dose: {bits}")),
    }

    let volume = ImageVolume {
        data,
        spacing,
        origin,
        iop: Some(iop),
        // RTDose volumes self-identify so the 3D pane uses the Otsu strategy
        // (HU thresholds make no sense for dose values).
        modality: Some("RTDOSE".to_owned()),
    };
    Ok((volume, iop, max_dose, label, dose_comment))
}
