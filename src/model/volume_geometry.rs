//! Where each voxel of an [`ImageVolume`](super::ImageVolume) sits (plan-76).
//!
//! The in-plane axes are always uniform (PixelSpacing). The slice axis is not:
//! a series acquired in zones (5 mm, then 3 mm, then 5 mm) has one slot per
//! acquired image, each at its own `ImagePositionPatient`. Resampling such a
//! stack onto a uniform grid would show interpolated pixels where acquired ones
//! belong, so the volume keeps the slots as acquired and records where each
//! one is. Every voxel ↔ mm conversion along the slice axis goes through this
//! type, never `z · dz`.
//!
//! Offsets along the slice normal are relative to slot 0, the volume origin.

use std::sync::Arc;

/// Smallest step accepted between two slots; anything closer is one plane.
const MIN_STEP_MM: f32 = 1e-3;

/// The geometry of an `[nz, ny, nx]` voxel grid.
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeGeometry {
    /// Distance between adjacent rows (the `y` index), PixelSpacing\[0\].
    row_mm: f32,
    /// Distance between adjacent columns (the `x` index), PixelSpacing\[1\].
    col_mm: f32,
    n_slices: usize,
    slices: SliceAxis,
}

/// How the slots of the slice axis are spaced.
#[derive(Clone, Debug, PartialEq)]
pub enum SliceAxis {
    /// Slot `z` at offset `z · step_mm` along the normal.
    Uniform { step_mm: f32 },
    /// Offset of each slot along the normal, relative to slot 0 (so the first
    /// entry is 0), strictly increasing, measured from the IPPs.
    Positions(Arc<[f32]>),
}

/// Rows of a coronal/sagittal reformat image (plan-76 §3.3).
///
/// Row `k` is centred at `start_mm + k · step_mm` along the slice normal. For
/// a uniform axis this is one row per slot (`start_mm = 0`, `step_mm = dz`);
/// for a non-uniform one it is a fine raster over the whole extent, so the
/// image has uniform rows again and every slot shows as a band of its own
/// thickness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliceRaster {
    pub start_mm: f32,
    pub step_mm: f32,
    pub rows: usize,
}

impl SliceRaster {
    /// Offset (mm along the normal) of the centre of row `k`.
    pub fn row_mm(&self, k: usize) -> f32 {
        self.start_mm + k as f32 * self.step_mm
    }

    /// Fractional row index of an offset.
    pub fn mm_to_row(&self, mm: f32) -> f32 {
        (mm - self.start_mm) / self.step_mm
    }

    /// Height of the raster image in mm.
    pub fn height_mm(&self) -> f32 {
        self.rows as f32 * self.step_mm
    }
}

/// Where a reformat row takes its pixels from: `(1 − weight)·lo + weight·hi`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowBlend {
    pub lo: usize,
    pub hi: usize,
    pub weight: f32,
}

impl VolumeGeometry {
    /// A grid with one step along every axis: `spacing = (dz, dy, dx)`.
    pub fn uniform((dz, dy, dx): (f32, f32, f32), n_slices: usize) -> Self {
        Self {
            row_mm: dy,
            col_mm: dx,
            n_slices,
            slices: SliceAxis::Uniform { step_mm: dz },
        }
    }

    /// A grid whose slots sit at `offsets_mm` along the normal (relative to any
    /// reference; they are re-based so slot 0 is at 0). `None` unless the
    /// offsets are finite and strictly increasing.
    pub fn from_positions(offsets_mm: &[f32], row_mm: f32, col_mm: f32) -> Option<Self> {
        let first = *offsets_mm.first()?;
        if offsets_mm.iter().any(|o| !o.is_finite())
            || offsets_mm.windows(2).any(|w| w[1] - w[0] < MIN_STEP_MM)
        {
            return None;
        }
        let rebased: Arc<[f32]> = offsets_mm.iter().map(|o| o - first).collect();
        Some(Self {
            row_mm,
            col_mm,
            n_slices: offsets_mm.len(),
            slices: SliceAxis::Positions(rebased),
        })
    }

    /// Distance between adjacent rows (`y` index) in mm.
    pub fn row_mm(&self) -> f32 {
        self.row_mm
    }

    /// Distance between adjacent columns (`x` index) in mm.
    pub fn col_mm(&self) -> f32 {
        self.col_mm
    }

    pub fn n_slices(&self) -> usize {
        self.n_slices
    }

    pub fn slice_axis(&self) -> &SliceAxis {
        &self.slices
    }

    /// `Some` only for a uniform axis. Code that needs a single slice step
    /// must handle `None` — the non-uniform case properly, or by refusing with
    /// a visible reason.
    pub fn uniform_step_mm(&self) -> Option<f32> {
        match &self.slices {
            SliceAxis::Uniform { step_mm } => Some(*step_mm),
            SliceAxis::Positions(_) => None,
        }
    }

    pub fn is_uniform(&self) -> bool {
        self.uniform_step_mm().is_some()
    }

    /// `(dz, dy, dx)` for a uniform grid, `None` for a non-uniform one.
    pub fn uniform_spacing(&self) -> Option<(f32, f32, f32)> {
        self.uniform_step_mm()
            .map(|dz| (dz, self.row_mm, self.col_mm))
    }

    /// The smallest step between two slots — **a resolution / tolerance hint,
    /// never a position.** Grids built in patient mm (SDF meshing, derived
    /// uniform grids) use it so they are at least as fine as the finest part of
    /// the stack. Never multiply a slot index by it.
    pub fn finest_step_mm(&self) -> f32 {
        match &self.slices {
            SliceAxis::Uniform { step_mm } => *step_mm,
            SliceAxis::Positions(p) => p
                .windows(2)
                .map(|w| w[1] - w[0])
                .fold(f32::INFINITY, f32::min)
                .clamp(MIN_STEP_MM, f32::MAX),
        }
    }

    /// `(finest slice step, row step, column step)` — the grid resolution for
    /// structures meshed in patient mm (SDF grids). **A resolution hint, never
    /// a position**: equal to `(dz, dy, dx)` on a uniform axis.
    pub fn resolution_hint_mm(&self) -> (f32, f32, f32) {
        (self.finest_step_mm(), self.row_mm, self.col_mm)
    }

    /// `(min, max)` step between neighbouring slots.
    pub fn step_range_mm(&self) -> (f32, f32) {
        match &self.slices {
            SliceAxis::Uniform { step_mm } => (*step_mm, *step_mm),
            SliceAxis::Positions(p) => {
                let steps = p.windows(2).map(|w| w[1] - w[0]);
                let (lo, hi) = steps.fold((f32::INFINITY, 0.0_f32), |(lo, hi), s| {
                    (lo.min(s), hi.max(s))
                });
                if lo.is_finite() { (lo, hi) } else { (0.0, 0.0) }
            }
        }
    }

    /// Offset of the last slot from the first, in mm.
    pub fn span_mm(&self) -> f32 {
        self.slot_to_mm(self.n_slices.saturating_sub(1) as f32)
    }

    /// Fractional slot → offset (mm) along the normal: linear between slots,
    /// extrapolated with the end step outside `[0, nz − 1]`.
    pub fn slot_to_mm(&self, z: f32) -> f32 {
        match &self.slices {
            SliceAxis::Uniform { step_mm } => z * step_mm,
            SliceAxis::Positions(p) => {
                let n = p.len();
                if n < 2 {
                    return 0.0;
                }
                let i = (z.floor().max(0.0) as usize).min(n - 2);
                let t = z - i as f32;
                p[i] + t * (p[i + 1] - p[i])
            }
        }
    }

    /// Offset (mm) → fractional slot; the inverse of [`Self::slot_to_mm`].
    pub fn mm_to_slot(&self, mm: f32) -> f32 {
        match &self.slices {
            SliceAxis::Uniform { step_mm } => {
                if *step_mm > 0.0 {
                    mm / step_mm
                } else {
                    0.0
                }
            }
            SliceAxis::Positions(p) => {
                let n = p.len();
                if n < 2 {
                    return 0.0;
                }
                // First slot whose position is above `mm`, kept in 1..=n-1 so
                // the segment [i-1, i] also extrapolates past both ends.
                let i = p.partition_point(|&x| x <= mm).clamp(1, n - 1);
                let (a, b) = (p[i - 1], p[i]);
                (i - 1) as f32 + (mm - a) / (b - a)
            }
        }
    }

    /// Nearest slot to an offset, with the distance to it (mm) — for "which
    /// image is this".
    pub fn nearest_slot(&self, mm: f32) -> (usize, f32) {
        let last = self.n_slices.saturating_sub(1);
        let z = (self.mm_to_slot(mm).round().max(0.0) as usize).min(last);
        // Rounding the fractional slot picks the nearer neighbour in mm too,
        // since the fraction is linear in mm within a segment.
        (z, (mm - self.slot_to_mm(z as f32)).abs())
    }

    /// Extent of slot `z` along the normal: halfway to each neighbour, and by
    /// the same half-step outward at either end of the stack.
    pub fn slot_bounds_mm(&self, z: usize) -> (f32, f32) {
        match &self.slices {
            SliceAxis::Uniform { step_mm } => {
                let c = z as f32 * step_mm;
                (c - 0.5 * step_mm, c + 0.5 * step_mm)
            }
            SliceAxis::Positions(p) => {
                let n = p.len();
                if n < 2 {
                    return (-0.5, 0.5);
                }
                let z = z.min(n - 1);
                let below = if z > 0 { p[z] - p[z - 1] } else { p[1] - p[0] };
                let above = if z + 1 < n {
                    p[z + 1] - p[z]
                } else {
                    p[n - 1] - p[n - 2]
                };
                (p[z] - 0.5 * below, p[z] + 0.5 * above)
            }
        }
    }

    /// The slot whose [`Self::slot_bounds_mm`] contain `mm`, or `None` beyond
    /// the outer bounds of the stack.
    pub fn slot_containing(&self, mm: f32) -> Option<usize> {
        let last = self.n_slices.checked_sub(1)?;
        if mm < self.slot_bounds_mm(0).0 || mm > self.slot_bounds_mm(last).1 {
            return None;
        }
        Some(self.nearest_slot(mm).0)
    }

    /// Half-width (mm) of the slab that belongs to slot `z` alone: the distance
    /// to its nearer neighbour boundary, so the slab never reaches past the
    /// midpoint towards either neighbour.
    pub fn slot_half_width_mm(&self, z: usize) -> f32 {
        let c = self.slot_to_mm(z as f32);
        let (lo, hi) = self.slot_bounds_mm(z);
        (c - lo).min(hi - c)
    }

    /// Distance (mm) from slot `z` to its nearer neighbouring slot — the slice
    /// spacing on a uniform axis. Twice [`Self::slot_half_width_mm`].
    pub fn slot_gap_mm(&self, z: usize) -> f32 {
        2.0 * self.slot_half_width_mm(z)
    }

    /// The rows of a coronal/sagittal reformat (see [`SliceRaster`]).
    pub fn reformat_raster(&self) -> SliceRaster {
        match &self.slices {
            SliceAxis::Uniform { step_mm } => SliceRaster {
                start_mm: 0.0,
                step_mm: *step_mm,
                rows: self.n_slices,
            },
            SliceAxis::Positions(_) => {
                // 0.5 mm is fine enough to place every band edge within ¼ mm;
                // a stack with sub-2 mm slices gets a proportionally finer
                // raster so its thinnest band still spans several rows.
                let step = 0.5_f32.min(self.finest_step_mm() / 4.0).max(0.05);
                let lo = self.slot_bounds_mm(0).0;
                let hi = self.slot_bounds_mm(self.n_slices.saturating_sub(1)).1;
                let rows = (((hi - lo) / step).ceil() as usize).max(1);
                SliceRaster {
                    start_mm: lo + 0.5 * step,
                    step_mm: step,
                    rows,
                }
            }
        }
    }

    /// Which slots reformat row `k` of `raster` is made of.
    ///
    /// `interpolate == false`: the slot whose [`Self::slot_bounds_mm`] contain
    /// the row (weight 0) — pixel values are repeated, never mixed.
    /// `interpolate == true`: a linear blend of the two slots around the row,
    /// weighted by true mm distance.
    pub fn raster_row_source(&self, raster: &SliceRaster, k: usize, interpolate: bool) -> RowBlend {
        let last = self.n_slices.saturating_sub(1);
        if self.is_uniform() && raster.rows == self.n_slices {
            let z = k.min(last);
            return RowBlend {
                lo: z,
                hi: z,
                weight: 0.0,
            };
        }
        let mm = raster.row_mm(k);
        if !interpolate {
            let (z, _) = self.nearest_slot(mm);
            return RowBlend {
                lo: z,
                hi: z,
                weight: 0.0,
            };
        }
        let f = self.mm_to_slot(mm).clamp(0.0, last as f32);
        let lo = (f.floor() as usize).min(last);
        let hi = (lo + 1).min(last);
        RowBlend {
            lo,
            hi,
            weight: if hi == lo { 0.0 } else { f - lo as f32 },
        }
    }

    /// Fractional voxel `[vx, vy, vz]` → patient mm (or MPR-local mm with a
    /// zero `origin`). `iop[0..3]` is the direction of increasing column index,
    /// `iop[3..6]` that of increasing row index.
    pub fn voxel_to_patient(&self, iop: [f32; 6], origin: [f32; 3], v: [f32; 3]) -> [f32; 3] {
        let (col_dir, row_dir, normal) = axes(iop);
        let u = v[0] * self.col_mm;
        let w = v[1] * self.row_mm;
        let n = self.slot_to_mm(v[2]);
        std::array::from_fn(|k| origin[k] + u * col_dir[k] + w * row_dir[k] + n * normal[k])
    }

    /// Patient mm → fractional voxel; the inverse of [`Self::voxel_to_patient`].
    /// Unclamped. `None` for a degenerate in-plane spacing.
    pub fn patient_to_voxel(
        &self,
        iop: [f32; 6],
        origin: [f32; 3],
        p: [f32; 3],
    ) -> Option<[f32; 3]> {
        if self.col_mm <= 0.0 || self.row_mm <= 0.0 {
            return None;
        }
        if let SliceAxis::Uniform { step_mm } = self.slices
            && step_mm <= 0.0
        {
            return None;
        }
        let (col_dir, row_dir, normal) = axes(iop);
        let off = [p[0] - origin[0], p[1] - origin[1], p[2] - origin[2]];
        Some([
            dot(off, col_dir) / self.col_mm,
            dot(off, row_dir) / self.row_mm,
            self.mm_to_slot(dot(off, normal)),
        ])
    }

    /// Same grid within `eps` mm on every axis (and the same slot count).
    pub fn approx_eq(&self, other: &Self, eps: f32) -> bool {
        let close = |a: f32, b: f32| (a - b).abs() < eps;
        self.n_slices == other.n_slices
            && close(self.row_mm, other.row_mm)
            && close(self.col_mm, other.col_mm)
            && match (&self.slices, &other.slices) {
                (SliceAxis::Uniform { step_mm: a }, SliceAxis::Uniform { step_mm: b }) => {
                    close(*a, *b)
                }
                _ => (0..self.n_slices)
                    .all(|z| close(self.slot_to_mm(z as f32), other.slot_to_mm(z as f32))),
            }
    }

    /// One-line description of the slice axis for the viewer status line, or
    /// `None` for a uniform axis.
    pub fn non_uniform_summary(&self) -> Option<String> {
        if self.is_uniform() {
            return None;
        }
        let (lo, hi) = self.step_range_mm();
        Some(format!(
            "non-uniform slice spacing: {lo:.1}–{hi:.1} mm ({} slices)",
            self.n_slices
        ))
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `(column direction, row direction, slice normal)` of an IOP.
fn axes(iop: [f32; 6]) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let c = [iop[0], iop[1], iop[2]];
    let r = [iop[3], iop[4], iop[5]];
    let n = [
        c[1] * r[2] - c[2] * r[1],
        c[2] * r[0] - c[0] * r[2],
        c[0] * r[1] - c[1] * r[0],
    ];
    (c, r, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AXIAL: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// 5 mm, then 3 mm, then 5 mm — the head-and-neck zoning in miniature.
    fn zoned() -> VolumeGeometry {
        VolumeGeometry::from_positions(&[10.0, 15.0, 20.0, 23.0, 26.0, 29.0, 34.0], 1.0, 1.0)
            .expect("increasing")
    }

    #[test]
    fn positions_are_rebased_to_slot_zero() {
        let g = zoned();
        assert_eq!(g.slot_to_mm(0.0), 0.0);
        assert_eq!(g.slot_to_mm(3.0), 13.0);
        assert_eq!(g.span_mm(), 24.0);
        assert_eq!(g.uniform_step_mm(), None);
        assert_eq!(g.step_range_mm(), (3.0, 5.0));
        assert_eq!(g.finest_step_mm(), 3.0);
    }

    #[test]
    fn from_positions_rejects_non_increasing() {
        assert!(VolumeGeometry::from_positions(&[0.0, 2.0, 2.0], 1.0, 1.0).is_none());
        assert!(VolumeGeometry::from_positions(&[0.0, 2.0, 1.0], 1.0, 1.0).is_none());
        assert!(VolumeGeometry::from_positions(&[], 1.0, 1.0).is_none());
    }

    #[test]
    fn slot_mm_round_trip() {
        let g = zoned();
        for i in 0..=60 {
            let z = -1.0 + i as f32 * 0.125;
            let back = g.mm_to_slot(g.slot_to_mm(z));
            assert!((back - z).abs() < 1e-4, "z {z} -> {back}");
        }
        let u = VolumeGeometry::uniform((2.5, 1.0, 1.0), 10);
        for i in 0..40 {
            let z = i as f32 * 0.3;
            assert!((u.mm_to_slot(u.slot_to_mm(z)) - z).abs() < 1e-4);
        }
    }

    #[test]
    fn nearest_slot_picks_the_closer_image() {
        let g = zoned();
        // Slots 2 and 3 sit at 10 and 13 mm.
        let (z, d) = g.nearest_slot(11.4);
        assert_eq!(z, 2);
        assert!((d - 1.4).abs() < 1e-4);
        let (z, d) = g.nearest_slot(11.6);
        assert_eq!(z, 3);
        assert!((d - 1.4).abs() < 1e-4);
        assert_eq!(g.nearest_slot(-50.0).0, 0);
        assert_eq!(g.nearest_slot(500.0).0, 6);
    }

    #[test]
    fn slot_bounds_at_ends_and_transition() {
        let g = zoned();
        assert_eq!(g.slot_bounds_mm(0), (-2.5, 2.5));
        // Slot 2 at 10 mm: 5 mm below, 3 mm above.
        assert_eq!(g.slot_bounds_mm(2), (7.5, 11.5));
        assert_eq!(g.slot_half_width_mm(2), 1.5);
        assert_eq!(g.slot_bounds_mm(6), (21.5, 26.5));
        let u = VolumeGeometry::uniform((2.0, 1.0, 1.0), 4);
        assert_eq!(u.slot_bounds_mm(0), (-1.0, 1.0));
        assert_eq!(u.slot_half_width_mm(3), 1.0);
    }

    #[test]
    fn uniform_and_positions_agree_on_uniform_input() {
        let u = VolumeGeometry::uniform((2.0, 0.5, 0.7), 5);
        let p = VolumeGeometry::from_positions(&[4.0, 6.0, 8.0, 10.0, 12.0], 0.5, 0.7).unwrap();
        for i in 0..=16 {
            let z = i as f32 * 0.25;
            assert!((u.slot_to_mm(z) - p.slot_to_mm(z)).abs() < 1e-5);
            assert!((u.mm_to_slot(z * 2.0) - p.mm_to_slot(z * 2.0)).abs() < 1e-5);
        }
        for z in 0..5 {
            assert_eq!(u.slot_bounds_mm(z), p.slot_bounds_mm(z));
            assert_eq!(
                u.nearest_slot(z as f32 * 2.0 + 0.7),
                p.nearest_slot(z as f32 * 2.0 + 0.7)
            );
        }
    }

    #[test]
    fn voxel_patient_round_trip_on_both_axis_kinds() {
        let oblique = {
            let a = 0.3_f32;
            [a.cos(), a.sin(), 0.0, 0.0, 0.0, -1.0]
        };
        let origin = [-100.0, 20.0, 300.0];
        for g in [VolumeGeometry::uniform((3.0, 0.8, 0.9), 7), {
            VolumeGeometry::from_positions(&[0.0, 5.0, 10.0, 13.0, 16.0, 19.0, 24.0], 0.8, 0.9)
                .unwrap()
        }] {
            for iop in [AXIAL, oblique] {
                let v = [12.25, 40.5, 3.4];
                let p = g.voxel_to_patient(iop, origin, v);
                let back = g.patient_to_voxel(iop, origin, p).unwrap();
                for k in 0..3 {
                    assert!((back[k] - v[k]).abs() < 1e-3, "{iop:?} {v:?} -> {back:?}");
                }
            }
        }
        // Slot 3 of the zoned axis lies 13 mm along the normal.
        let g = VolumeGeometry::from_positions(&[0.0, 5.0, 10.0, 13.0], 1.0, 1.0).unwrap();
        assert_eq!(
            g.voxel_to_patient(AXIAL, [0.0; 3], [0.0, 0.0, 3.0]),
            [0.0, 0.0, 13.0]
        );
    }

    #[test]
    fn uniform_raster_is_one_row_per_slot() {
        let u = VolumeGeometry::uniform((2.5, 1.0, 1.0), 9);
        let r = u.reformat_raster();
        assert_eq!((r.start_mm, r.step_mm, r.rows), (0.0, 2.5, 9));
        for k in 0..9 {
            assert_eq!(
                u.raster_row_source(&r, k, true),
                RowBlend {
                    lo: k,
                    hi: k,
                    weight: 0.0
                }
            );
        }
    }

    #[test]
    fn non_uniform_raster_shows_bands_of_true_thickness() {
        let g = zoned();
        let r = g.reformat_raster();
        assert_eq!(r.step_mm, 0.5);
        // Covers -2.5 .. 26.5 mm.
        assert_eq!(r.rows, 58);
        let rows_of = |z: usize| {
            (0..r.rows)
                .filter(|&k| g.raster_row_source(&r, k, false).lo == z)
                .count()
        };
        assert_eq!(rows_of(0), 10); // 5 mm band (half of it extrapolated)
        assert_eq!(rows_of(1), 10); // 5 mm
        assert_eq!(rows_of(3), 6); // 3 mm
        assert_eq!(rows_of(6), 10);
        // Nearest never mixes.
        assert!((0..r.rows).all(|k| g.raster_row_source(&r, k, false).weight == 0.0));
        // Interpolated rows are weighted by true mm distance between slot 2
        // (10 mm) and slot 3 (13 mm).
        let k = r.mm_to_row(11.5).round() as usize;
        let b = g.raster_row_source(&r, k, true);
        assert_eq!((b.lo, b.hi), (2, 3));
        let want = (r.row_mm(k) - 10.0) / 3.0;
        assert!((b.weight - want).abs() < 1e-4);
    }
}
