use std::sync::atomic::{AtomicUsize, Ordering};

use ndarray::{Array2, Array3, ArrayView2, s};
use rayon::prelude::*;

use super::raw_frame::RawFrame;
use super::slice_lattice::plan_slice_lattice;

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
    /// What sits on each Z slice, present only when [`Self::build`] had to
    /// insert slices because the series was missing instances. `None` for the
    /// whole volume means every slice is the frame at the same index — a
    /// complete stack, or a volume never built from one (a dose grid, a
    /// synthesized extent).
    ///
    /// Callers that keep per-slice side data (SOP instance UIDs, say) must
    /// re-index it through this map, or it desynchronizes from the volume.
    pub slice_source: Option<Vec<SliceOrigin>>,
    /// What kind of MR acquisition this is (plan-38) — `None` for every other
    /// modality, and for an MR volume whose probe message had not arrived by
    /// the time the build started. Travels with the volume for the same reason
    /// [`Self::modality`] does: the 3-D surface extraction needs to know what
    /// the intensities mean, and has no other way to ask.
    pub mr: Option<super::mr_acquisition::MrAcquisition>,
}

/// What occupies one Z slice of an [`ImageVolume`] built from a slice stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SliceOrigin {
    /// The instance acquired at this position, by index into the frame list
    /// [`ImageVolume::build`] was given.
    Instance(usize),
    /// No instance was acquired here; the pixels are a copy of the neighbouring
    /// frame named by the index, put there by
    /// [`ImageVolume::fill_single_slice_gaps`].
    Copied(usize),
    /// No instance was acquired here and nothing stands in for it.
    Blank,
}

impl SliceOrigin {
    /// The instance acquired at this slice, or `None` for a gap — filled or
    /// not. A copied slice deliberately reports `None`: it borrows a
    /// neighbour's pixels, but no instance exists at that position and nothing
    /// may attribute it to one.
    pub fn instance(self) -> Option<usize> {
        match self {
            SliceOrigin::Instance(i) => Some(i),
            SliceOrigin::Copied(_) | SliceOrigin::Blank => None,
        }
    }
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
    ///
    /// When the frames' `ImagePositionPatient` values show the series is
    /// missing instances, the gaps are kept: the stack is laid out on the
    /// lattice the present slices lie on (see [`plan_slice_lattice`]) and the
    /// unoccupied slots are left blank, so nothing is pulled down into a
    /// missing slice's place. The slice axis then takes its spacing from those
    /// positions rather than from `spacing_mm.0`, and [`Self::slice_source`]
    /// records the layout. A complete stack is unaffected.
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

        // A series with missing instances must keep the holes: closing the
        // stack up would move every slice above a gap off its real patient
        // coordinate.
        let slice_source = plan_slice_lattice(frames, iop)
            .filter(|lattice| lattice.missing() > 0)
            .map(|lattice| {
                log::warn!(
                    "Slice stack is missing {} instance(s): reconstructing the {} present \
                     slices on their own {:.3} mm lattice and leaving the gaps blank",
                    lattice.missing(),
                    frames.len(),
                    lattice.spacing_mm,
                );
                (lattice.spacing_mm, lattice.slots)
            });

        let spacing = match (&slice_source, spacing_mm) {
            // The measured lattice is authoritative for the slice axis once we
            // know the metadata spacing does not describe the stack as stored.
            (Some((dz, _)), Some((_, dy, dx))) => (*dz, dy, dx),
            (Some((dz, _)), None) => (*dz, 1.0, 1.0),
            (None, s) => s.unwrap_or((1.0, 1.0, 1.0)),
        };
        // Z slot -> index into `frames`; identity for a complete stack.
        let slots: Vec<Option<usize>> = match &slice_source {
            Some((_, slots)) => slots.clone(),
            None => (0..frames.len()).map(Some).collect(),
        };
        let nz = slots.len();
        // Zero is water in HU, which would draw a missing slice as tissue.
        let gap_value = gap_fill_value(modality.as_deref());

        let mut data = Array3::<f32>::zeros([nz, rows as usize, cols as usize]);
        let counter = AtomicUsize::new(0);

        // `zeros` allocates a single contiguous C-order block — par_chunks_mut
        // divides it into non-overlapping per-slice mutable views.
        let flat = data
            .as_slice_mut()
            .expect("freshly allocated Array3 is contiguous");

        flat.par_chunks_mut(slice_len)
            .zip(slots.par_iter())
            .for_each(|(dst_flat, slot)| {
                let Some(frame) = slot.map(|i| &frames[i]) else {
                    // Nothing was acquired here — hold the space open.
                    if gap_value != 0.0 {
                        dst_flat.fill(gap_value);
                    }
                    return;
                };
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
                // Counts decoded frames, not slots, so callers that sized their
                // progress bar by `frames.len()` still finish at 100%.
                let done = counter.fetch_add(1, Ordering::Relaxed) + 1;
                on_progress(done);
            });

        Some(Self {
            data,
            spacing,
            origin: origin.unwrap_or([0.0, 0.0, 0.0]),
            iop,
            modality,
            slice_source: slice_source.map(|(_, slots)| {
                slots
                    .into_iter()
                    .map(|s| s.map_or(SliceOrigin::Blank, SliceOrigin::Instance))
                    .collect()
            }),
            mr: None,
        })
    }

    /// Number of Z slices with no acquired instance behind them — the series'
    /// gaps, whether or not something has since been copied into them. `0` for
    /// a complete stack.
    pub fn missing_slices(&self) -> usize {
        self.slice_source.as_ref().map_or(0, |slots| {
            slots.iter().filter(|s| s.instance().is_none()).count()
        })
    }

    /// How many of those gaps are standing in with a copy of a neighbour.
    pub fn filled_slices(&self) -> usize {
        self.slice_source.as_ref().map_or(0, |slots| {
            slots
                .iter()
                .filter(|s| matches!(s, SliceOrigin::Copied(_)))
                .count()
        })
    }

    /// Copy the slice below into every gap that is exactly one slice wide, and
    /// report how many were filled.
    ///
    /// Deliberately limited to single-slice gaps: repeating one image across a
    /// one-slice hole reads as the mild duplication artefact it is, whereas
    /// smearing it over a wider gap would invent anatomy that was never
    /// acquired. Wider gaps stay blank. Off unless the user asks for it.
    ///
    /// A filled slice is marked [`SliceOrigin::Copied`] and never becomes an
    /// `Instance` — it carries a neighbour's pixels, not a neighbour's identity.
    pub fn fill_single_slice_gaps(&mut self) -> usize {
        let Some(slots) = &self.slice_source else {
            return 0;
        };
        // An isolated gap has an acquired slice on both sides. The lattice
        // never leaves the first or last slot empty, but bounds-check anyway
        // rather than depend on that from over here.
        let copies: Vec<(usize, usize, usize)> = (0..slots.len())
            .filter(|&z| slots[z] == SliceOrigin::Blank)
            .filter_map(|z| {
                let below = z.checked_sub(1)?;
                let source = slots.get(below)?.instance()?;
                slots.get(z + 1)?.instance()?;
                Some((z, below, source))
            })
            .collect();

        for &(z, from_z, source) in &copies {
            let (src, mut dst) = self
                .data
                .multi_slice_mut((s![from_z, .., ..], s![z, .., ..]));
            dst.assign(&src);
            if let Some(slots) = &mut self.slice_source {
                slots[z] = SliceOrigin::Copied(source);
            }
        }
        copies.len()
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

/// Value written into a slice the series never delivered.
///
/// Whatever it is, it has to *read* as empty under that modality's default
/// window: for CT that is air, since 0 HU is water and would paint a missing
/// slice as solid tissue. Everywhere else the pixel floor is 0.
fn gap_fill_value(modality: Option<&str>) -> f32 {
    match modality {
        Some(m) if m.eq_ignore_ascii_case("CT") => -1000.0,
        _ => 0.0,
    }
}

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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const AXIAL: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// One 1x1 slice at `z` mm holding the single value `value`.
    fn frame(z: f32, value: u16) -> RawFrame {
        RawFrame::Gray {
            bytes: value.to_le_bytes().to_vec(),
            rows: 1,
            cols: 1,
            bits_allocated: 16,
            pixel_repr: 0,
            rescale_slope: 1.0,
            rescale_intercept: 0.0,
            invert: false,
            image_position: Some([0.0, 0.0, z]),
            image_orientation: Some(AXIAL),
            pixel_spacing_mm: Some((1.0, 1.0)),
        }
    }

    #[test]
    fn missing_slice_leaves_a_hole_instead_of_shifting_the_stack() {
        // z = 4 was never delivered.
        let frames = [frame(0.0, 100), frame(2.0, 200), frame(6.0, 300)];
        let volume = ImageVolume::build(
            &frames,
            // Metadata claims 7 mm; the positions say otherwise, and they win.
            Some((7.0, 1.0, 1.0)),
            Some([0.0, 0.0, 0.0]),
            Some(AXIAL),
            Some("CT".to_owned()),
            |_| {},
        )
        .expect("build");

        assert_eq!(volume.n_slices(), 4);
        assert!((volume.spacing.0 - 2.0).abs() < 1e-4);
        assert_eq!(volume.missing_slices(), 1);
        assert_eq!(volume.filled_slices(), 0);
        assert_eq!(
            volume.slice_source,
            Some(vec![
                SliceOrigin::Instance(0),
                SliceOrigin::Instance(1),
                SliceOrigin::Blank,
                SliceOrigin::Instance(2),
            ])
        );
        // The third image stays at its own z, and the hole reads as air.
        assert_eq!(volume.data[[1, 0, 0]], 200.0);
        assert_eq!(volume.data[[2, 0, 0]], -1000.0);
        assert_eq!(volume.data[[3, 0, 0]], 300.0);
    }

    #[test]
    fn complete_stack_keeps_its_metadata_spacing() {
        let frames = [frame(0.0, 100), frame(2.0, 200), frame(4.0, 300)];
        let volume = ImageVolume::build(
            &frames,
            Some((5.0, 1.0, 1.0)),
            None,
            Some(AXIAL),
            Some("CT".to_owned()),
            |_| {},
        )
        .expect("build");

        assert_eq!(volume.n_slices(), 3);
        assert!((volume.spacing.0 - 5.0).abs() < 1e-4);
        assert_eq!(volume.missing_slices(), 0);
        assert!(volume.slice_source.is_none());
    }

    #[test]
    fn a_one_slice_gap_can_be_filled_from_the_slice_below() {
        let frames = [frame(0.0, 100), frame(2.0, 200), frame(6.0, 300)];
        let mut volume = ImageVolume::build(
            &frames,
            None,
            None,
            Some(AXIAL),
            Some("CT".to_owned()),
            |_| {},
        )
        .expect("build");

        assert_eq!(volume.fill_single_slice_gaps(), 1);
        assert_eq!(volume.data[[2, 0, 0]], 200.0);
        // Geometry is untouched: the copy occupies the gap, it does not close it.
        assert_eq!(volume.n_slices(), 4);
        assert_eq!(volume.data[[3, 0, 0]], 300.0);
        // Still a gap, just no longer an empty one — and still not an instance.
        assert_eq!(volume.missing_slices(), 1);
        assert_eq!(volume.filled_slices(), 1);
        assert_eq!(
            volume.slice_source.as_ref().expect("layout")[2],
            SliceOrigin::Copied(1)
        );
        assert_eq!(
            volume.slice_source.as_ref().expect("layout")[2].instance(),
            None
        );

        // Idempotent: a second pass finds nothing left to fill.
        assert_eq!(volume.fill_single_slice_gaps(), 0);
    }

    #[test]
    fn a_wider_gap_is_left_alone() {
        // 2 and 4 are both absent — filling would invent two slices of anatomy.
        let frames = [frame(0.0, 100), frame(2.0, 200), frame(8.0, 300)];
        let mut volume = ImageVolume::build(
            &frames,
            None,
            None,
            Some(AXIAL),
            Some("CT".to_owned()),
            |_| {},
        )
        .expect("build");

        assert_eq!(volume.missing_slices(), 2);
        assert_eq!(volume.fill_single_slice_gaps(), 0);
        assert_eq!(volume.filled_slices(), 0);
        assert_eq!(volume.data[[2, 0, 0]], -1000.0);
        assert_eq!(volume.data[[3, 0, 0]], -1000.0);
    }

    #[test]
    fn filling_a_complete_stack_is_a_no_op() {
        let frames = [frame(0.0, 100), frame(2.0, 200), frame(4.0, 300)];
        let mut volume =
            ImageVolume::build(&frames, None, None, Some(AXIAL), None, |_| {}).expect("build");
        assert_eq!(volume.fill_single_slice_gaps(), 0);
        assert!(volume.slice_source.is_none());
    }

    #[test]
    fn progress_never_counts_more_than_the_frames_it_was_given() {
        let frames = [frame(0.0, 1), frame(2.0, 2), frame(8.0, 3)];
        let high_water = std::sync::atomic::AtomicUsize::new(0);
        let volume = ImageVolume::build(&frames, None, None, Some(AXIAL), None, |done| {
            high_water.fetch_max(done, Ordering::Relaxed);
        })
        .expect("build");

        assert_eq!(volume.missing_slices(), 2);
        assert_eq!(high_water.load(Ordering::Relaxed), frames.len());
    }
}
