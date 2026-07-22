use std::sync::atomic::{AtomicUsize, Ordering};

use ndarray::{Array2, Array3, ArrayView2, s};
use rayon::prelude::*;

use super::raw_frame::RawFrame;

/// A 3-D voxel volume built from a sorted stack of DICOM frames.
///
/// Data are stored as Hounsfield-unit f32 values (rescale slope + intercept
/// already applied). Layout: `data[[z, y, x]]` where z is the slice axis,
/// y the row axis, and x the column axis.
pub struct ImageVolume {
    /// Shape `[n_slices, rows, cols]`, values in HU.
    pub data: Array3<f32>,
    /// Physical voxel spacing in millimetres: `(dz, dy, dx)`.
    pub spacing: (f32, f32, f32),
    /// DICOM ImagePositionPatient of the first (z=0) slice in mm.
    pub origin: [f32; 3],
    /// DICOM ImageOrientationPatient (0020,0037) — six direction cosines.
    /// `iop[0..3]` is the direction of increasing column index (the DICOM
    /// "first row" cosines) and `iop[3..6]` the direction of increasing row
    /// index, matching `geometry::voxel_to_patient`. Required to map voxel
    /// indices into patient LPS millimetres.
    pub iop: Option<[f32; 6]>,
    /// DICOM Modality (0008,0060), uppercased — e.g. `"CT"`, `"MR"`, `"RTDOSE"`.
    /// Travels with the volume so downstream consumers (the 3D pane in
    /// particular) can pick modality-specific behaviour without any
    /// out-of-band plumbing.
    pub modality: Option<String>,
}

impl ImageVolume {
    // -----------------------------------------------------------------------
    // Construction
    // -----------------------------------------------------------------------

    /// Build a volume from a sorted slice of `RawFrame::Gray` frames.
    ///
    /// Returns `None` if `frames` is empty or contains non-Gray frames
    /// (RGB series cannot be reconstructed into an MPR volume).
    ///
    /// `spacing_mm` — `(slice_thickness, row_spacing, col_spacing)` in mm,
    /// defaulting to `(1.0, 1.0, 1.0)` when the caller has no metadata.
    /// `iop`/`modality` are the DICOM ImageOrientationPatient and Modality
    /// values; both travel with the volume.
    pub fn build(
        frames: &[RawFrame],
        spacing_mm: Option<(f32, f32, f32)>,
        origin: Option<[f32; 3]>,
        iop: Option<[f32; 6]>,
        modality: Option<String>,
        on_progress: impl Fn(usize) + Send + Sync,
    ) -> Option<Self> {
        if frames.is_empty() {
            return None;
        }

        let (rows, cols) = frames[0].dims();
        let nz = frames.len();
        let slice_len = rows as usize * cols as usize;

        // Pre-validate: all frames must be Gray with consistent dimensions.
        for frame in frames {
            match frame {
                RawFrame::Gray {
                    rows: fr, cols: fc, ..
                } => {
                    if *fr != rows || *fc != cols {
                        return None;
                    }
                }
                RawFrame::Rgb { .. } => return None,
            }
        }

        let mut data = Array3::<f32>::zeros([nz, rows as usize, cols as usize]);
        let counter = AtomicUsize::new(0);

        // `zeros` allocates a single contiguous C-order block — par_chunks_mut
        // divides it into non-overlapping per-slice mutable views.
        let flat = data
            .as_slice_mut()
            .expect("freshly allocated Array3 is contiguous");

        flat.par_chunks_mut(slice_len)
            .zip(frames.par_iter())
            .for_each(|(dst_flat, frame)| {
                if let RawFrame::Gray {
                    bytes,
                    bits_allocated,
                    pixel_repr,
                    rescale_slope: slope,
                    rescale_intercept: intercept,
                    ..
                } = frame
                {
                    let dst = ndarray::ArrayViewMut2::from_shape(
                        (rows as usize, cols as usize),
                        dst_flat,
                    )
                    .expect("slice length matches frame dims");
                    decode_into_slice(bytes, *bits_allocated, *pixel_repr, *slope, *intercept, dst);
                }
                let done = counter.fetch_add(1, Ordering::Relaxed) + 1;
                on_progress(done);
            });

        Some(Self {
            data,
            spacing: spacing_mm.unwrap_or((1.0, 1.0, 1.0)),
            origin: origin.unwrap_or([0.0, 0.0, 0.0]),
            iop,
            modality,
        })
    }

    // -----------------------------------------------------------------------
    // Dimensions
    // -----------------------------------------------------------------------

    pub fn n_slices(&self) -> usize {
        self.data.shape()[0]
    }
    pub fn rows(&self) -> usize {
        self.data.shape()[1]
    }
    pub fn cols(&self) -> usize {
        self.data.shape()[2]
    }

    // -----------------------------------------------------------------------
    // Slice extraction
    // -----------------------------------------------------------------------

    /// Zero-copy axial (transversal) slice at slice index `z`.
    ///
    /// Returns a 2-D view with shape `[rows, cols]`.
    pub fn axial_slice(&self, z: usize) -> ArrayView2<'_, f32> {
        let z = z.min(self.n_slices().saturating_sub(1));
        self.data.slice(s![z, .., ..])
    }

    /// Coronal slice at row index `y` — requires a copy because the memory
    /// layout is not contiguous along the Y axis.
    ///
    /// Returns a 2-D array with shape `[n_slices, cols]` (Z × X).
    pub fn coronal_slice(&self, y: usize) -> Array2<f32> {
        let y = y.min(self.rows().saturating_sub(1));
        self.data.slice(s![.., y, ..]).to_owned()
    }

    /// Sagittal slice at column index `x` — requires a copy.
    ///
    /// Returns a 2-D array with shape `[n_slices, rows]` (Z × Y).
    pub fn sagittal_slice(&self, x: usize) -> Array2<f32> {
        let x = x.min(self.cols().saturating_sub(1));
        self.data.slice(s![.., .., x]).to_owned()
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Decode one frame's raw bytes into HU values and write them into `dst`.
fn decode_into_slice(
    bytes: &[u8],
    bits_allocated: u16,
    pixel_repr: u16,
    slope: f64,
    intercept: f64,
    mut dst: ndarray::ArrayViewMut2<'_, f32>,
) {
    let rows = dst.shape()[0];
    let cols = dst.shape()[1];
    let total = rows * cols;

    match (bits_allocated, pixel_repr) {
        (16, 1) => {
            for (i, b) in bytes.chunks_exact(2).take(total).enumerate() {
                let raw = i16::from_le_bytes([b[0], b[1]]) as f64;
                let hu = (raw * slope + intercept) as f32;
                dst[[i / cols, i % cols]] = hu;
            }
        }
        (16, _) => {
            for (i, b) in bytes.chunks_exact(2).take(total).enumerate() {
                let raw = u16::from_le_bytes([b[0], b[1]]) as f64;
                let hu = (raw * slope + intercept) as f32;
                dst[[i / cols, i % cols]] = hu;
            }
        }
        (8, _) => {
            for (i, &b) in bytes.iter().take(total).enumerate() {
                let hu = (b as f64 * slope + intercept) as f32;
                dst[[i / cols, i % cols]] = hu;
            }
        }
        _ => { /* leave zeros */ }
    }
}
