//! RT Dose decoding: the dose grid (Gy) on the frame lattice its Grid Frame
//! Offset Vector lays out, and the Dose Comment.
//!
//! Moved out of `app/dose_worker/mod.rs` (plan-77 phase 4). The worker keeps
//! retrieval, placement into the canvas frame (registration, resampling) and
//! summation.

use crate::model::{DecodedDose, ImageVolume, VolumeGeometry};
use dicom_dictionary_std::tags;
use log::warn;
use ndarray::{Array3, Axis, Zip};
use std::sync::Arc;

/// Relative tolerance on the frame steps for a grid to count as even.
const FRAME_STEP_TOL: f32 = 1e-3;

pub(crate) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(crate) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Unit vector along `v`; `v` unchanged when it is (near) zero.
pub(crate) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt();
    if len > 1e-6 { v.map(|c| c / len) } else { v }
}

/// Decode a retrieved RT Dose object into a `DecodedDose` grid. Returns
/// `(decoded, dose_comment)`.
pub(crate) fn decode_dose_object(
    obj: &dicom_object::DefaultDicomObject,
) -> Result<(DecodedDose, String), String> {
    // ── Geometry tags ─────────────────────────────────────────────────────────
    let rows = obj
        .element_opt(tags::ROWS)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .ok_or("Missing Rows tag")? as usize;
    let cols = obj
        .element_opt(tags::COLUMNS)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .ok_or("Missing Columns tag")? as usize;
    let nframes = obj
        .element_opt(tags::NUMBER_OF_FRAMES)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u32>().ok())
        .unwrap_or(1) as usize;
    let bits = obj
        .element_opt(tags::BITS_ALLOCATED)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u16>().ok())
        .unwrap_or(32);

    let iop: [f32; 6] = obj
        .element_opt(tags::IMAGE_ORIENTATION_PATIENT)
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
        .element_opt(tags::IMAGE_POSITION_PATIENT)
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
        .element_opt(tags::PIXEL_SPACING)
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
        .element_opt(tags::GRID_FRAME_OFFSET_VECTOR)
        .ok()
        .flatten()
        .and_then(|e| e.strings().ok())
        .map(|v| {
            v.iter()
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .collect()
        })
        .unwrap_or_default();
    let lattice = frame_lattice(&offsets, nframes);

    // The volume starts at the lowest plane along the normal, which is frame
    // 0's IPP only when the offsets ascend.
    let normal = normalize3(cross3([iop[0], iop[1], iop[2]], [iop[3], iop[4], iop[5]]));
    let origin: [f32; 3] = std::array::from_fn(|i| origin[i] + lattice.first * normal[i]);

    // DoseGridScaling: stored integer → Gy.
    let scaling = obj
        .element_opt(tags::DOSE_GRID_SCALING)
        .ok()
        .flatten()
        .and_then(|e| e.to_float64().ok())
        .unwrap_or(1.0) as f32;

    let dose_comment = obj
        .element_opt(tags::DOSE_COMMENT)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    // ── Pixel data ────────────────────────────────────────────────────────────
    // Borrowed when the value is held as bytes, as it normally is; this used to
    // copy the whole pixel payload (~100 MB for a plan dose) unconditionally.
    let signed = obj
        .element_opt(tags::PIXEL_REPRESENTATION)
        .ok()
        .flatten()
        .and_then(|e| e.to_int::<u16>().ok())
        == Some(1);
    let pixel_data = obj
        .element_opt(tags::PIXEL_DATA)
        .ok()
        .flatten()
        .ok_or("Missing PixelData tag")?;
    // Native (uncompressed) pixel data is read in place: dicom-rs already holds
    // it in native byte order, whatever the transfer syntax. Only encapsulated
    // (compressed) data goes through the decoder.
    let (data, max_dose) = if pixel_data.value().fragments().is_some() {
        use dicom_pixeldata::PixelDecoder as _;
        let decoded = obj
            .decode_pixel_data()
            .map_err(|e| format!("Could not decode pixel data: {e}"))?;
        dose_grid_from_pixels(decoded.data(), [nframes, rows, cols], bits, signed, scaling)?
    } else {
        let px_bytes = pixel_data
            .to_bytes()
            .map_err(|e| format!("Could not read pixel data: {e}"))?;
        dose_grid_from_pixels(&px_bytes, [nframes, rows, cols], bits, signed, scaling)?
    };
    let data = lattice.resample(data);

    let geometry = lattice.geometry(data.shape()[0], row_sp, col_sp);
    // RTDose volumes self-identify so the 3D pane uses the Otsu strategy
    // (HU thresholds make no sense for dose values).
    let volume =
        ImageVolume::with_geometry(data, geometry, origin, Some(iop), Some("RTDOSE".to_owned()));
    Ok((
        DecodedDose {
            volume: Arc::new(volume),
            iop,
            max_gy: max_dose,
        },
        dose_comment,
    ))
}

/// Where the frames of an RT Dose lie along the grid normal, and how to turn
/// them into the ascending stack an `ImageVolume` needs.
///
/// GridFrameOffsetVector (3004,000C) may descend (frame 0 is then the
/// *highest* plane) and need not be evenly spaced. Stacking the frames in
/// stored order `|offset1 - offset0|` apart mirrors a descending grid about
/// frame 0, and puts every frame after an uneven step at the wrong height.
/// An uneven grid keeps its frames at their own offsets (plan-76): nothing is
/// interpolated, the volume's slice axis records the positions.
#[derive(Debug, PartialEq)]
pub(crate) struct FrameLattice {
    /// Position of output slice 0 relative to frame 0 along the normal (mm).
    pub(crate) first: f32,
    /// Output slice spacing (mm), always positive; for an uneven grid the
    /// finest step.
    pub(crate) step: f32,
    /// Per output slice: the two source frames bracketing it and the weight of
    /// the second. `None` when the output is the stored stack unchanged.
    pub(crate) slices: Option<Vec<(usize, usize, f32)>>,
    /// Offset of every output slice relative to output slice 0, for an uneven
    /// grid. `None` when the slices are `step` apart.
    pub(crate) positions: Option<Vec<f32>>,
}

/// Work out the frame lattice from GridFrameOffsetVector. Offsets are taken
/// relative to the first entry, which covers both the relative form (starting
/// at 0) and the absolute one (starting at the IPP's position).
pub(crate) fn frame_lattice(offsets: &[f32], nframes: usize) -> FrameLattice {
    let unchanged = |step: f32| FrameLattice {
        first: 0.0,
        step,
        slices: None,
        positions: None,
    };
    if nframes < 2 {
        return unchanged(1.0);
    }
    if offsets.len() != nframes || offsets.iter().any(|o| !o.is_finite()) {
        warn!(
            "[dose_worker] GridFrameOffsetVector has {} usable values for {nframes} frames; \
             assuming evenly spaced ascending frames",
            offsets.len()
        );
        let step = match offsets {
            [a, b, ..] if (b - a).abs() > 1e-4 => (b - a).abs(),
            _ => 1.0,
        };
        return unchanged(step);
    }

    let rel: Vec<f32> = offsets.iter().map(|o| o - offsets[0]).collect();
    let mut order: Vec<usize> = (0..nframes).collect();
    order.sort_by(|&a, &b| rel[a].total_cmp(&rel[b]));
    let pos: Vec<f32> = order.iter().map(|&i| rel[i]).collect();
    let (lo, hi) = (pos[0], pos[nframes - 1]);
    let (min_step, max_step) = pos
        .windows(2)
        .map(|w| w[1] - w[0])
        .fold((f32::INFINITY, 0.0_f32), |(a, b), d| (a.min(d), b.max(d)));
    if min_step <= 1e-4 {
        warn!("[dose_worker] GridFrameOffsetVector repeats a plane; stacking frames as stored");
        return unchanged(((hi - lo) / (nframes - 1) as f32).max(1.0));
    }

    let mean_step = (hi - lo) / (nframes - 1) as f32;
    if max_step - min_step <= FRAME_STEP_TOL * mean_step {
        if order.iter().enumerate().all(|(s, &i)| s == i) {
            return unchanged(mean_step);
        }
        return FrameLattice {
            first: lo,
            step: mean_step,
            slices: Some(order.iter().map(|&i| (i, i, 0.0)).collect()),
            positions: None,
        };
    }

    // Uneven: keep every frame at its own offset, in ascending order.
    warn!(
        "[dose_worker] GridFrameOffsetVector is unevenly spaced (steps {min_step:.3} to \
         {max_step:.3} mm); keeping all {nframes} frames at their own offsets"
    );
    let in_order = order.iter().enumerate().all(|(s, &i)| s == i);
    FrameLattice {
        first: lo,
        step: min_step,
        slices: (!in_order).then(|| order.iter().map(|&i| (i, i, 0.0)).collect()),
        positions: Some(pos.iter().map(|p| p - lo).collect()),
    }
}

impl FrameLattice {
    /// The volume geometry of the output stack.
    pub(crate) fn geometry(&self, n_slices: usize, row_mm: f32, col_mm: f32) -> VolumeGeometry {
        self.positions
            .as_deref()
            .and_then(|p| VolumeGeometry::from_positions(p, row_mm, col_mm))
            .unwrap_or_else(|| VolumeGeometry::uniform((self.step, row_mm, col_mm), n_slices))
    }

    /// Rearrange the stored `[frames, rows, columns]` grid onto this lattice.
    pub(crate) fn resample(&self, data: Array3<f32>) -> Array3<f32> {
        let Some(slices) = &self.slices else {
            return data;
        };
        let (_, rows, cols) = data.dim();
        let mut out = Array3::<f32>::zeros([slices.len(), rows, cols]);
        for (s, &(a, b, t)) in slices.iter().enumerate() {
            Zip::from(out.index_axis_mut(Axis(0), s))
                .and(data.index_axis(Axis(0), a))
                .and(data.index_axis(Axis(0), b))
                .for_each(|o, &va, &vb| *o = va + (vb - va) * t);
        }
        out
    }
}

/// Convert RT Dose pixel data into a `[frames, rows, columns]` grid in Gy, and
/// the grid's maximum (never below 0).
///
/// Samples are read in native byte order (how dicom-rs holds native pixel
/// data and how its decoder returns encapsulated data), as two's complement
/// when `signed` (PixelRepresentation 1, allowed for DoseType ERROR), and
/// scaled by DoseGridScaling (3004,000E). The grid is laid out in exactly the
/// order the samples are stored, so it is built in one pass over the byte
/// chunks rather than by indexing each voxel: a plan dose has tens of
/// millions of them.
pub(crate) fn dose_grid_from_pixels(
    px_bytes: &[u8],
    [nframes, rows, cols]: [usize; 3],
    bits: u16,
    signed: bool,
    scaling: f32,
) -> Result<(Array3<f32>, f32), String> {
    let need = nframes * rows * cols * (bits as usize / 8);
    if px_bytes.len() < need {
        return Err(format!(
            "Pixel data too short: got {} bytes, need {need} ({nframes}×{rows}×{cols}×{}B)",
            px_bytes.len(),
            bits / 8,
        ));
    }
    let bytes = &px_bytes[..need];
    let values: Vec<f32> = match (bits, signed) {
        (32, false) => bytes
            .chunks_exact(4)
            .map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as f32 * scaling)
            .collect(),
        (32, true) => bytes
            .chunks_exact(4)
            .map(|b| i32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as f32 * scaling)
            .collect(),
        (16, false) => bytes
            .chunks_exact(2)
            .map(|b| u16::from_ne_bytes([b[0], b[1]]) as f32 * scaling)
            .collect(),
        (16, true) => bytes
            .chunks_exact(2)
            .map(|b| i16::from_ne_bytes([b[0], b[1]]) as f32 * scaling)
            .collect(),
        _ => return Err(format!("Unsupported BitsAllocated for RT Dose: {bits}")),
    };
    let max = values
        .iter()
        .fold(0.0f32, |max, &v| if v > max { v } else { max });
    let grid = Array3::from_shape_vec([nframes, rows, cols], values)
        .map_err(|e| format!("RT Dose grid shape: {e}"))?;
    Ok((grid, max))
}
