use std::sync::atomic::{AtomicUsize, Ordering};

use ndarray::{Array2, Array3, ArrayView2, s};
use rayon::prelude::*;

use super::raw_frame::RawFrame;
use super::slice_lattice::{StackLayout, plan_slice_lattice};
use super::volume_geometry::VolumeGeometry;

/// A header slice spacing further than this (mm, or 1 % of the step if larger)
/// from the measured one is reported.
const HEADER_SPACING_TOL_MM: f32 = 0.05;

/// A 3-D voxel volume built from a sorted stack of DICOM frames.
///
/// Data are stored as Hounsfield-unit f32 values (rescale slope + intercept
/// already applied). Layout: `data[[z, y, x]]` where z is the slice axis,
/// y the row axis, and x the column axis.
pub struct ImageVolume {
    /// Shape `[n_slices, rows, cols]`, values in HU.
    pub data: Array3<f32>,
    /// Where every voxel sits: the in-plane spacing and the slice axis, which
    /// may be non-uniform (plan-76). All voxel <-> mm conversions go through it.
    pub geometry: VolumeGeometry,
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
    /// Per Z slot, the offset (mm along the normal, relative to the volume
    /// origin) of the `ImagePositionPatient` of the instance in it, measured,
    /// or `None` for a gap. `None` for the whole volume when the positions are
    /// unknown (consecutive stacking, synthesized grids). This is the plane the
    /// image was acquired in -- what a contour referencing it must lie on --
    /// independent of where the geometry draws the slot.
    pub slot_ipp_offsets_mm: Option<Vec<Option<f32>>>,
    /// Set when the header spacing contradicts the measured positions, or the
    /// slice axis is non-uniform: shown to the user, since a verification tool
    /// must surface such inconsistencies.
    pub spacing_notice: Option<String>,
    /// The acquired colour of every voxel, same `[nz, ny, nx]` layout as
    /// `data`, for a volume built from RGB frames (a fusion screenshot stack,
    /// say). `data` then holds the luminance, so everything that computes on
    /// voxel values (DVH, 3D, probes) keeps working; the 2-D slices are drawn
    /// from this instead. `None` for a grayscale volume and for every derived
    /// one ([`Self::with_data`], [`Self::uniform_resampled`]) — whose values no
    /// longer match these colours.
    pub color: Option<Array3<[u8; 3]>>,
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

    /// Build a volume from a sorted slice of frames, all `Gray` or all `Rgb`.
    ///
    /// Returns `None` if `frames` is empty, mixes grayscale and colour frames,
    /// or the frames differ in size. A colour stack fills [`Self::color`] and
    /// stores its luminance in `data`.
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
    #[tracing::instrument(name = "volume.build", skip_all, fields(frames = frames.len()))]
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

        // Pre-validate: one kind of frame, all of the same size.
        let is_color = frames[0].is_rgb();
        if frames
            .iter()
            .any(|f| f.dims() != (rows, cols) || f.is_rgb() != is_color)
        {
            return None;
        }

        let header_dz = spacing_mm.map(|s| s.0);
        let (dy, dx) = spacing_mm.map_or((1.0, 1.0), |s| (s.1, s.2));

        // Z slot -> index into `frames`, the slice-axis geometry, and the
        // measured offset of every frame.
        let (slots, geometry, frame_offsets) = match plan_slice_lattice(frames, iop) {
            Some(StackLayout::Lattice(lattice)) => {
                // A series with missing instances must keep the holes: closing
                // the stack up would move every slice above a gap off its real
                // patient coordinate.
                if lattice.missing() > 0 {
                    log::warn!(
                        "Slice stack is missing {} instance(s): reconstructing the {} present \
                         slices on their own {:.3} mm lattice and leaving the gaps blank",
                        lattice.missing(),
                        frames.len(),
                        lattice.spacing_mm,
                    );
                }
                let n = lattice.len();
                let geometry = lattice
                    .slot_offsets_mm
                    .as_deref()
                    .and_then(|offsets| VolumeGeometry::from_positions(offsets, dy, dx))
                    .unwrap_or_else(|| VolumeGeometry::uniform((lattice.spacing_mm, dy, dx), n));
                (lattice.slots, geometry, Some(lattice.frame_offsets_mm))
            }
            Some(StackLayout::NonUniform { offsets_mm }) => {
                match VolumeGeometry::from_positions(&offsets_mm, dy, dx) {
                    Some(geometry) => {
                        log::warn!(
                            "Slice stack is not evenly stepped: keeping all {} slices at their \
                             measured positions ({})",
                            frames.len(),
                            geometry.non_uniform_summary().unwrap_or_default(),
                        );
                        let slots = (0..frames.len()).map(Some).collect();
                        (slots, geometry, Some(offsets_mm))
                    }
                    None => consecutive(frames.len(), spacing_mm),
                }
            }
            None => {
                if frames.len() > 1 {
                    log::info!(
                        "Slice stack has no usable positions (missing IPPs, duplicates or mixed \
                         orientations): stacking {} frames consecutively at the header spacing \
                         {header_dz:?}",
                        frames.len(),
                    );
                }
                consecutive(frames.len(), spacing_mm)
            }
        };
        let spacing_notice = frame_offsets
            .as_ref()
            .and_then(|_| header_spacing_notice(&geometry, header_dz));
        if let Some(notice) = &spacing_notice {
            log::warn!("{notice}");
        }
        let slot_ipp_offsets_mm: Option<Vec<Option<f32>>> = frame_offsets.map(|offsets| {
            slots
                .iter()
                .map(|slot| slot.and_then(|i| offsets.get(i).copied()))
                .collect()
        });
        let complete = slots.iter().enumerate().all(|(z, s)| *s == Some(z));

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

        // A gap's colour is black ([0, 0, 0], the zeroed default).
        let mut color =
            is_color.then(|| Array3::<[u8; 3]>::default([nz, rows as usize, cols as usize]));

        // Fill one Z slot: its luminance/HU slice and, for a colour volume,
        // its colour slice.
        let fill = |dst_flat: &mut [f32],
                    color_flat: Option<&mut [[u8; 3]]>,
                    slot: &Option<usize>| {
            let Some(frame) = slot.map(|i| &frames[i]) else {
                // Nothing was acquired here — hold the space open.
                if gap_value != 0.0 {
                    dst_flat.fill(gap_value);
                }
                return;
            };
            match frame {
                RawFrame::Gray {
                    bytes,
                    bits_allocated,
                    pixel_repr,
                    rescale_slope: slope,
                    rescale_intercept: intercept,
                    ..
                } => {
                    let dst = ndarray::ArrayViewMut2::from_shape(
                        (rows as usize, cols as usize),
                        dst_flat,
                    )
                    .expect("slice length matches frame dims");
                    decode_into_slice(bytes, *bits_allocated, *pixel_repr, *slope, *intercept, dst);
                }
                RawFrame::Rgb { rgba, .. } => {
                    if let Some(color_flat) = color_flat {
                        for ((px, luma), rgb) in rgba
                            .chunks_exact(4)
                            .zip(dst_flat.iter_mut())
                            .zip(color_flat.iter_mut())
                        {
                            *rgb = [px[0], px[1], px[2]];
                            *luma = luminance(*rgb);
                        }
                    }
                }
            }
            // Counts decoded frames, not slots, so callers that sized their
            // progress bar by `frames.len()` still finish at 100%.
            let done = counter.fetch_add(1, Ordering::Relaxed) + 1;
            on_progress(done);
        };
        match color.as_mut() {
            None => flat
                .par_chunks_mut(slice_len)
                .zip(slots.par_iter())
                .for_each(|(dst, slot)| fill(dst, None, slot)),
            Some(color) => flat
                .par_chunks_mut(slice_len)
                .zip(
                    color
                        .as_slice_mut()
                        .expect("freshly allocated Array3 is contiguous")
                        .par_chunks_mut(slice_len),
                )
                .zip(slots.par_iter())
                .for_each(|((dst, color), slot)| fill(dst, Some(color), slot)),
        }

        Some(Self {
            data,
            geometry,
            origin: origin.unwrap_or([0.0, 0.0, 0.0]),
            iop,
            modality,
            slice_source: (!complete).then(|| {
                slots
                    .into_iter()
                    .map(|s| s.map_or(SliceOrigin::Blank, SliceOrigin::Instance))
                    .collect()
            }),
            mr: None,
            slot_ipp_offsets_mm,
            spacing_notice,
            color,
        })
    }

    /// A volume on a uniform grid with no acquisition history: a dose grid, a
    /// resampled or synthesized volume. `spacing = (dz, dy, dx)`.
    pub fn uniform(
        data: Array3<f32>,
        spacing: (f32, f32, f32),
        origin: [f32; 3],
        iop: Option<[f32; 6]>,
        modality: Option<String>,
    ) -> Self {
        let nz = data.shape()[0];
        Self::with_geometry(
            data,
            VolumeGeometry::uniform(spacing, nz),
            origin,
            iop,
            modality,
        )
    }

    /// A volume on the given grid with no acquisition history.
    pub fn with_geometry(
        data: Array3<f32>,
        geometry: VolumeGeometry,
        origin: [f32; 3],
        iop: Option<[f32; 6]>,
        modality: Option<String>,
    ) -> Self {
        debug_assert_eq!(data.shape()[0], geometry.n_slices());
        Self {
            data,
            geometry,
            origin,
            iop,
            modality,
            slice_source: None,
            mr: None,
            slot_ipp_offsets_mm: None,
            spacing_notice: None,
            color: None,
        }
    }

    /// The same volume with other voxel values (same shape, same geometry and
    /// acquisition metadata). Any colour is dropped: it shows the acquired
    /// pixels, which the new values (a defaced copy, say) no longer are.
    pub fn with_data(&self, data: Array3<f32>) -> Self {
        debug_assert_eq!(data.shape(), self.data.shape());
        Self {
            data,
            geometry: self.geometry.clone(),
            origin: self.origin,
            iop: self.iop,
            modality: self.modality.clone(),
            slice_source: self.slice_source.clone(),
            mr: self.mr,
            slot_ipp_offsets_mm: self.slot_ipp_offsets_mm.clone(),
            spacing_notice: self.spacing_notice.clone(),
            color: None,
        }
    }

    /// The volume's IOP, or patient-axial when it has none.
    pub fn iop_or_identity(&self) -> [f32; 6] {
        self.iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    }

    /// Unit slice normal (column cosine × row cosine), the direction slot
    /// offsets are measured along.
    pub fn slice_normal(&self) -> [f32; 3] {
        let o = self.iop_or_identity();
        let n = [
            o[1] * o[5] - o[2] * o[4],
            o[2] * o[3] - o[0] * o[5],
            o[0] * o[4] - o[1] * o[3],
        ];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > f32::EPSILON {
            [n[0] / len, n[1] / len, n[2] / len]
        } else {
            [0.0, 0.0, 1.0]
        }
    }

    /// Fractional voxel `[x, y, z]` -> patient mm.
    pub fn voxel_to_patient(&self, v: [f32; 3]) -> [f32; 3] {
        self.geometry
            .voxel_to_patient(self.iop_or_identity(), self.origin, v)
    }

    /// This volume on a uniform slice grid, for consumers that need one
    /// (marching cubes, iso-surfaces, mask grids) — a **derived** volume, never
    /// shown as the acquired images (plan-76 §3.5). `None` for a volume that is
    /// uniform already — use it as is. A non-uniform one is resampled along the
    /// normal at its finest step (at most `4 × n_slices` slices), each slice
    /// linearly interpolated between the two acquired slots around it by true
    /// mm distance.
    pub fn uniform_resampled(&self) -> Option<ImageVolume> {
        if self.geometry.is_uniform() {
            return None;
        }
        let geom = &self.geometry;
        let n = self.n_slices();
        let span = geom.span_mm();
        let n_out = ((span / geom.finest_step_mm()).round() as usize + 1).clamp(2, 4 * n.max(1));
        let step = span / (n_out - 1) as f32;
        let (rows, cols) = (self.rows(), self.cols());
        let mut data = Array3::<f32>::zeros([n_out, rows, cols]);
        data.axis_iter_mut(ndarray::Axis(0))
            .into_par_iter()
            .enumerate()
            .for_each(|(k, mut out)| {
                let f = geom.mm_to_slot(k as f32 * step).clamp(0.0, (n - 1) as f32);
                let lo = f.floor() as usize;
                let hi = (lo + 1).min(n - 1);
                let t = f - lo as f32;
                let (a, b) = (
                    self.data.slice(s![lo, .., ..]),
                    self.data.slice(s![hi, .., ..]),
                );
                ndarray::Zip::from(&mut out)
                    .and(&a)
                    .and(&b)
                    .for_each(|o, &va, &vb| *o = va + (vb - va) * t);
            });
        let mut out = ImageVolume::uniform(
            data,
            (step, geom.row_mm(), geom.col_mm()),
            self.origin,
            self.iop,
            self.modality.clone(),
        );
        out.mr = self.mr;
        Some(out)
    }

    /// Patient mm -> fractional voxel `[x, y, z]`, unclamped.
    pub fn patient_to_voxel(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        self.geometry
            .patient_to_voxel(self.iop_or_identity(), self.origin, p)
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
            if let Some(color) = &mut self.color {
                let (src, mut dst) = color.multi_slice_mut((s![from_z, .., ..], s![z, .., ..]));
                dst.assign(&src);
            }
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

    /// Coronal reformat at row `y` on the geometry's display raster
    /// ([`VolumeGeometry::reformat_raster`]): shape `[raster rows, cols]`.
    /// Identical to [`Self::coronal_slice`] on a uniform axis. On a non-uniform
    /// one each raster row is the slot covering it (`interpolate == false`,
    /// values repeated, never mixed) or a blend of the two slots around it by
    /// true mm distance.
    pub fn coronal_reformat(&self, y: usize, interpolate: bool) -> Array2<f32> {
        let y = y.min(self.rows().saturating_sub(1));
        self.reformat(self.data.slice(s![.., y, ..]), interpolate)
    }

    /// Sagittal reformat at column `x`: shape `[raster rows, rows]`. See
    /// [`Self::coronal_reformat`].
    pub fn sagittal_reformat(&self, x: usize, interpolate: bool) -> Array2<f32> {
        let x = x.min(self.cols().saturating_sub(1));
        self.reformat(self.data.slice(s![.., .., x]), interpolate)
    }

    /// Lay a `[nz, n]` plane out on the display raster.
    fn reformat(&self, plane: ArrayView2<'_, f32>, interpolate: bool) -> Array2<f32> {
        reformat_on_raster(&self.geometry, plane, interpolate, |a, c, w| {
            a + (c - a) * w
        })
    }

    // -----------------------------------------------------------------------
    // Colour slices (RGB volumes only)
    // -----------------------------------------------------------------------

    /// The colour of axial slice `z`, shape `[rows, cols]`; `None` for a
    /// grayscale volume.
    pub fn color_axial_slice(&self, z: usize) -> Option<ArrayView2<'_, [u8; 3]>> {
        let color = self.color.as_ref()?;
        let z = z.min(self.n_slices().saturating_sub(1));
        Some(color.slice(s![z, .., ..]))
    }

    /// Colour counterpart of [`Self::coronal_reformat`].
    pub fn color_coronal_reformat(&self, y: usize, interpolate: bool) -> Option<Array2<[u8; 3]>> {
        let color = self.color.as_ref()?;
        let y = y.min(self.rows().saturating_sub(1));
        Some(reformat_on_raster(
            &self.geometry,
            color.slice(s![.., y, ..]),
            interpolate,
            lerp_rgb,
        ))
    }

    /// Colour counterpart of [`Self::sagittal_reformat`].
    pub fn color_sagittal_reformat(&self, x: usize, interpolate: bool) -> Option<Array2<[u8; 3]>> {
        let color = self.color.as_ref()?;
        let x = x.min(self.cols().saturating_sub(1));
        Some(reformat_on_raster(
            &self.geometry,
            color.slice(s![.., .., x]),
            interpolate,
            lerp_rgb,
        ))
    }

    /// The acquired colour at voxel `[z, y, x]`, for a colour volume.
    pub fn color_at(&self, z: usize, y: usize, x: usize) -> Option<[u8; 3]> {
        self.color.as_ref()?.get([z, y, x]).copied()
    }
}

/// Lay a `[nz, n]` plane out on `geom`'s display raster
/// ([`VolumeGeometry::reformat_raster`]): a copy on a uniform axis; on a
/// non-uniform one each raster row is the slot covering it, or a blend of the
/// two slots around it (`lerp(lo, hi, weight)`) when `interpolate` is set.
fn reformat_on_raster<T: Copy + Default>(
    geom: &VolumeGeometry,
    plane: ArrayView2<'_, T>,
    interpolate: bool,
    lerp: impl Fn(T, T, f32) -> T,
) -> Array2<T> {
    if geom.is_uniform() {
        return plane.to_owned();
    }
    let raster = geom.reformat_raster();
    let n = plane.shape()[1];
    let mut out = Array2::<T>::default([raster.rows, n]);
    for (k, mut row) in out.outer_iter_mut().enumerate() {
        let b = geom.raster_row_source(&raster, k, interpolate);
        let lo = plane.row(b.lo);
        if b.weight == 0.0 {
            row.assign(&lo);
        } else {
            let hi = plane.row(b.hi);
            ndarray::Zip::from(&mut row)
                .and(&lo)
                .and(&hi)
                .for_each(|o, &a, &c| *o = lerp(a, c, b.weight));
        }
    }
    out
}

fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

/// Rec. 601 luma of an 8-bit RGB pixel, 0–255 — what a colour volume stores
/// as its voxel value.
fn luminance([r, g, b]: [u8; 3]) -> f32 {
    0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Identity slots on a uniform grid at the header spacing -- the layout when
/// the positions cannot be used.
fn consecutive(
    n: usize,
    spacing_mm: Option<(f32, f32, f32)>,
) -> (Vec<Option<usize>>, VolumeGeometry, Option<Vec<f32>>) {
    let spacing = spacing_mm.unwrap_or((1.0, 1.0, 1.0));
    (
        (0..n).map(Some).collect(),
        VolumeGeometry::uniform(spacing, n),
        None,
    )
}

/// The user-facing notice when the header slice spacing does not describe the
/// stack as its positions lay it out, or the stack is non-uniform.
fn header_spacing_notice(geometry: &VolumeGeometry, header_dz: Option<f32>) -> Option<String> {
    let header_dz = header_dz.filter(|h| h.is_finite() && *h > 0.0);
    match geometry.uniform_step_mm() {
        Some(step) => {
            let h = header_dz?;
            let tol = HEADER_SPACING_TOL_MM.max(0.01 * step);
            ((h - step).abs() > tol).then(|| {
                format!(
                    "Slice spacing mismatch: the image positions are {step:.2} mm apart, but the \
                     header (SpacingBetweenSlices / SliceThickness) says {h:.2} mm. The positions \
                     are used."
                )
            })
        }
        None => {
            let (lo, hi) = geometry.step_range_mm();
            let header = header_dz
                .map(|h| format!(" The header of the first instance says {h:.2} mm."))
                .unwrap_or_default();
            Some(format!(
                "Non-uniform slice spacing: the image positions are {lo:.2}–{hi:.2} mm apart \
                 ({} slices). Every image is shown at its own position; reformats show each \
                 slice as a band of its own thickness.{header}",
                geometry.n_slices()
            ))
        }
    }
}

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
        let dz = volume.geometry.uniform_step_mm().expect("uniform");
        assert!((dz - 2.0).abs() < 1e-4);
        assert_eq!(
            volume.slot_ipp_offsets_mm,
            Some(vec![Some(0.0), Some(2.0), None, Some(6.0)])
        );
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
    fn complete_stack_uses_its_measured_spacing_and_reports_the_header() {
        let frames = [frame(0.0, 100), frame(2.0, 200), frame(4.0, 300)];
        let volume = ImageVolume::build(
            &frames,
            // A wrong SpacingBetweenSlices: the positions say 2 mm.
            Some((5.0, 1.0, 1.0)),
            None,
            Some(AXIAL),
            Some("CT".to_owned()),
            |_| {},
        )
        .expect("build");

        assert_eq!(volume.n_slices(), 3);
        let dz = volume.geometry.uniform_step_mm().expect("uniform");
        assert!((dz - 2.0).abs() < 1e-4);
        assert_eq!(volume.missing_slices(), 0);
        assert!(volume.slice_source.is_none());
        let notice = volume.spacing_notice.expect("mismatch reported");
        assert!(
            notice.contains("2.00 mm") && notice.contains("5.00 mm"),
            "{notice}"
        );
    }

    #[test]
    fn matching_header_says_nothing() {
        let frames = [frame(0.0, 100), frame(2.0, 200), frame(4.0, 300)];
        let volume = ImageVolume::build(
            &frames,
            Some((2.0, 1.0, 1.0)),
            None,
            Some(AXIAL),
            None,
            |_| {},
        )
        .expect("build");
        assert!(volume.spacing_notice.is_none());
    }

    #[test]
    fn non_uniform_stack_keeps_one_slot_per_frame_at_its_position() {
        // 5 mm, 5 mm, then 3 mm, 3 mm, then 5 mm.
        let zs = [-900.0, -895.0, -890.0, -887.0, -884.0, -879.0];
        let frames: Vec<RawFrame> = zs
            .iter()
            .enumerate()
            .map(|(i, &z)| frame(z, 100 + i as u16))
            .collect();
        let volume = ImageVolume::build(
            &frames,
            Some((5.0, 1.0, 1.0)),
            Some([0.0, 0.0, -900.0]),
            Some(AXIAL),
            Some("CT".to_owned()),
            |_| {},
        )
        .expect("build");

        assert_eq!(volume.n_slices(), 6);
        assert!(volume.slice_source.is_none());
        assert_eq!(volume.geometry.uniform_step_mm(), None);
        for (z, &want) in zs.iter().enumerate() {
            let got = volume.voxel_to_patient([0.0, 0.0, z as f32])[2];
            assert!((got - want).abs() < 1e-3, "slot {z}: {got} vs {want}");
            // Every slot holds its own acquired pixels -- nothing interpolated.
            assert_eq!(volume.data[[z, 0, 0]], 100.0 + z as f32);
        }
        assert!(
            volume
                .spacing_notice
                .expect("reported")
                .contains("Non-uniform")
        );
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

    #[test]
    fn non_uniform_reformat_shows_bands_without_mixing() {
        // Slots at 0, 5, 8 mm holding 100, 200, 300.
        let frames = [frame(0.0, 100), frame(5.0, 200), frame(8.0, 300)];
        let volume =
            ImageVolume::build(&frames, None, None, Some(AXIAL), None, |_| {}).expect("build");
        assert!(!volume.geometry.is_uniform());
        let raster = volume.geometry.reformat_raster();

        let nearest = volume.coronal_reformat(0, false);
        assert_eq!(nearest.shape(), [raster.rows, 1]);
        // Only acquired values, each as a band of its slot's thickness.
        let count = |v: f32| nearest.iter().filter(|&&x| x == v).count();
        assert_eq!(count(100.0) + count(200.0) + count(300.0), raster.rows);
        assert_eq!(count(100.0), 10); // 5 mm band at 0.5 mm rows
        assert_eq!(count(200.0), 8); // 2.5 below + 1.5 above
        assert_eq!(count(300.0), 6); // 1.5 below + 1.5 extrapolated above

        // Interpolated: a blend weighted by true mm distance.
        let lin = volume.sagittal_reformat(0, true);
        let k = raster.mm_to_row(6.5).round() as usize;
        let mm = raster.row_mm(k);
        let want = 200.0 + 100.0 * (mm - 5.0) / 3.0;
        assert!((lin[[k, 0]] - want).abs() < 1e-3);

        // A uniform volume's reformat is the plain one-row-per-slot slice.
        let uniform = ImageVolume::build(
            &[frame(0.0, 1), frame(2.0, 2), frame(4.0, 3)],
            None,
            None,
            Some(AXIAL),
            None,
            |_| {},
        )
        .expect("build");
        assert_eq!(uniform.coronal_reformat(0, true), uniform.coronal_slice(0));
    }

    #[test]
    fn uniform_resampling_is_derived_and_linear_in_mm() {
        // 2.5 mm then 1.5 mm, values 10 per mm: any linear-in-mm blend of
        // them is exactly 10 × its offset.
        let frames = [frame(0.0, 0), frame(2.5, 25), frame(4.0, 40)];
        let volume =
            ImageVolume::build(&frames, None, None, Some(AXIAL), None, |_| {}).expect("build");
        let resampled = volume.uniform_resampled().expect("non-uniform resamples");
        let step = resampled.geometry.uniform_step_mm().expect("uniform");
        assert!(
            step <= 1.5 + 1e-5,
            "at least as fine as the finest step: {step}"
        );
        let last = resampled.n_slices() - 1;
        assert!((last as f32 * step - 4.0).abs() < 1e-4, "spans the stack");
        for z in 0..=last {
            let want = 10.0 * z as f32 * step;
            assert!((resampled.data[[z, 0, 0]] - want).abs() < 1e-3, "slice {z}");
        }
        assert!(
            ImageVolume::build(&frames[..2], None, None, Some(AXIAL), None, |_| {})
                .unwrap()
                .uniform_resampled()
                .is_none()
        );
    }

    /// One 1x2 colour slice at `z` mm: pixel 0 is `rgb`, pixel 1 its inverse.
    fn rgb_frame(z: f32, rgb: [u8; 3]) -> RawFrame {
        let inv = rgb.map(|c| 255 - c);
        let mut f = RawFrame::rgb(
            vec![rgb[0], rgb[1], rgb[2], 255, inv[0], inv[1], inv[2], 255],
            1,
            2,
        );
        f.set_geometry(Some([0.0, 0.0, z]), Some(AXIAL), Some((1.0, 1.0)));
        f
    }

    #[test]
    fn a_colour_stack_keeps_its_colours_and_stores_luminance() {
        let frames = [
            rgb_frame(0.0, [255, 0, 0]),
            rgb_frame(1.0, [0, 255, 0]),
            rgb_frame(2.0, [0, 0, 255]),
        ];
        let v = ImageVolume::build(&frames, None, None, Some(AXIAL), Some("OT".into()), |_| {})
            .expect("a colour stack builds");
        assert_eq!(v.data.shape(), [3, 1, 2]);
        assert_eq!(v.color_at(0, 0, 0), Some([255, 0, 0]));
        assert_eq!(v.color_at(1, 0, 1), Some([255, 0, 255]));
        assert_eq!(v.color_at(2, 0, 0), Some([0, 0, 255]));
        assert!((v.data[[0, 0, 0]] - 0.299 * 255.0).abs() < 1e-3);
        assert!((v.data[[1, 0, 0]] - 0.587 * 255.0).abs() < 1e-3);
        // Reformats carry the colour along the slice axis.
        let coronal = v.color_coronal_reformat(0, false).expect("colour");
        assert_eq!(coronal.shape(), [3, 2]);
        assert_eq!(coronal[[1, 0]], [0, 255, 0]);
        let sagittal = v.color_sagittal_reformat(1, false).expect("colour");
        assert_eq!(sagittal[[2, 0]], [255, 255, 0]);
        // A derived volume has other values, so it drops the colour.
        assert!(v.with_data(v.data.clone()).color.is_none());
    }

    #[test]
    fn a_colour_gap_is_black_and_a_filled_one_copies_the_colour_below() {
        let frames = [
            rgb_frame(0.0, [10, 20, 30]),
            rgb_frame(1.0, [40, 50, 60]),
            rgb_frame(3.0, [70, 80, 90]),
        ];
        let mut v =
            ImageVolume::build(&frames, None, None, Some(AXIAL), None, |_| {}).expect("build");
        assert_eq!(v.n_slices(), 4);
        assert_eq!(v.color_at(2, 0, 0), Some([0, 0, 0]));
        assert_eq!(v.fill_single_slice_gaps(), 1);
        assert_eq!(v.color_at(2, 0, 0), Some([40, 50, 60]));
    }

    #[test]
    fn colour_and_grayscale_frames_do_not_mix() {
        // A 1x2 grey frame, the same size as `rgb_frame`'s.
        let mut gray = frame(1.0, 7);
        if let RawFrame::Gray { bytes, cols, .. } = &mut gray {
            *bytes = vec![7, 0, 8, 0];
            *cols = 2;
        }
        let frames = [rgb_frame(0.0, [1, 2, 3]), gray];
        assert!(ImageVolume::build(&frames, None, None, Some(AXIAL), None, |_| {}).is_none());
    }

    #[test]
    fn a_grayscale_volume_has_no_colour_slices() {
        let v = ImageVolume::build(
            &[frame(0.0, 1), frame(1.0, 2)],
            None,
            None,
            Some(AXIAL),
            None,
            |_| {},
        )
        .unwrap();
        assert!(v.color_axial_slice(0).is_none());
        assert!(v.color_coronal_reformat(0, true).is_none());
        assert!(v.color_at(0, 0, 0).is_none());
    }
}
