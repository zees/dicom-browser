use rayon::prelude::*;

use crate::config::DoseInterpolation;
use crate::model::{DoseColorStop, ImageVolume, VolumeGeometry};

use super::super::geometry::{cross3, dot3};
use super::params::DoseOverlayParams;

// ── Dose-wash compositing ─────────────────────────────────────────────────────

/// Trilinear sample of the dose volume at a continuous voxel position.
pub(in crate::ui::mpr_viewer) fn dose_sample_trilinear(
    vol: &ImageVolume,
    zf: f32,
    rf: f32,
    cf: f32,
) -> f32 {
    let nz = vol.n_slices() as isize;
    let nr = vol.rows() as isize;
    let nc = vol.cols() as isize;

    let z0 = zf.floor() as isize;
    let z1 = z0 + 1;
    let r0 = rf.floor() as isize;
    let r1 = r0 + 1;
    let c0 = cf.floor() as isize;
    let c1 = c0 + 1;

    let tz = zf - zf.floor();
    let tr = rf - rf.floor();
    let tc = cf - cf.floor();

    let s = |z: isize, r: isize, c: isize| -> f32 {
        if z < 0 || z >= nz || r < 0 || r >= nr || c < 0 || c >= nc {
            return 0.0;
        }
        vol.axial_slice(z as usize)[[r as usize, c as usize]]
    };

    let c00 = s(z0, r0, c0) * (1.0 - tc) + s(z0, r0, c1) * tc;
    let c10 = s(z0, r1, c0) * (1.0 - tc) + s(z0, r1, c1) * tc;
    let c01 = s(z1, r0, c0) * (1.0 - tc) + s(z1, r0, c1) * tc;
    let c11 = s(z1, r1, c0) * (1.0 - tc) + s(z1, r1, c1) * tc;

    let c0_ = c00 * (1.0 - tr) + c10 * tr;
    let c1_ = c01 * (1.0 - tr) + c11 * tr;

    c0_ * (1.0 - tz) + c1_ * tz
}

/// Sample the dose volume at a continuous voxel position `(zf, rf, cf)` with
/// the chosen interpolation. Nearest returns the stored value of the voxel
/// whose box `[k − 0.5, k + 0.5)` contains the point (clamped onto the grid).
pub(in crate::ui::mpr_viewer) fn dose_sample(
    vol: &ImageVolume,
    mode: DoseInterpolation,
    zf: f32,
    rf: f32,
    cf: f32,
) -> f32 {
    match mode {
        DoseInterpolation::Linear => dose_sample_trilinear(vol, zf, rf, cf),
        DoseInterpolation::Nearest => {
            let idx = |f: f32, n: usize| (f.round().max(0.0) as usize).min(n.saturating_sub(1));
            let z = idx(zf, vol.n_slices());
            vol.axial_slice(z)[[idx(rf, vol.rows()), idx(cf, vol.cols())]]
        }
    }
}

/// Alpha-blend a dose-wash colour over an opaque pixel ("over" operator).
///
/// `dose_color` is a premultiplied `Color32`, exactly as egui would blend the
/// same colour drawn as a separate layer — so the beam-plane view (which bakes
/// the wash in) matches the MPR viewports (which draw it on top).
#[inline]
fn blend_dose_pixel(primary: egui::Color32, dose_color: egui::Color32) -> egui::Color32 {
    let ia = 1.0 - dose_color.a() as f32 / 255.0;
    egui::Color32::from_rgb(
        (primary.r() as f32 * ia + dose_color.r() as f32) as u8,
        (primary.g() as f32 * ia + dose_color.g() as f32) as u8,
        (primary.b() as f32 * ia + dose_color.b() as f32) as u8,
    )
}

/// Mapping from patient mm to continuous dose grid coordinates
/// `[col, row, mm along the slice normal]`. Column `k` covers
/// `[k − 0.5, k + 0.5)`, likewise rows; along the normal each slice covers its
/// [`VolumeGeometry::slot_bounds_mm`] (a dose grid's `GridFrameOffsetVector`
/// may be uneven, plan-76). The coordinates are affine in patient mm, so a row
/// of texels is a straight line through them. That box is the grid's
/// footprint, outside which nothing is drawn.
pub(in crate::ui::mpr_viewer) struct DoseGridMap {
    origin: [f32; 3],
    /// Unit column, row and slice directions in patient space.
    dirs: [[f32; 3]; 3],
    /// Patient mm per coordinate unit along `dirs`: `(dx, dy, 1)`.
    spacing: [f32; 3],
    /// Voxel counts along `dirs`: `(cols, rows, slices)`.
    n: [usize; 3],
    /// Footprint along each coordinate.
    bounds: [(f32, f32); 3],
    geometry: VolumeGeometry,
}

impl DoseGridMap {
    pub(in crate::ui::mpr_viewer) fn new(dose: &DoseOverlayParams) -> Self {
        Self::from_grid(&dose.volume, dose.iop)
    }

    /// Map for the dose grid `volume` with orientation `iop`.
    pub(in crate::ui::mpr_viewer) fn from_grid(volume: &ImageVolume, iop: [f32; 6]) -> Self {
        let col = [iop[0], iop[1], iop[2]];
        let row = [iop[3], iop[4], iop[5]];
        let geometry = volume.geometry.clone();
        let n = [volume.cols(), volume.rows(), volume.n_slices()];
        let slices = (
            geometry.slot_bounds_mm(0).0,
            geometry.slot_bounds_mm(n[2].saturating_sub(1)).1,
        );
        Self {
            origin: volume.origin,
            dirs: [col, row, cross3(col, row)],
            spacing: [geometry.col_mm(), geometry.row_mm(), 1.0],
            n,
            bounds: [(-0.5, n[0] as f32 - 0.5), (-0.5, n[1] as f32 - 0.5), slices],
            geometry,
        }
    }

    /// Dose at the patient point `p` exactly as the dose wash shows it there,
    /// or `None` outside the grid's footprint. `volume` must be the grid this
    /// map was built from.
    pub(in crate::ui::mpr_viewer) fn dose_at(
        &self,
        volume: &ImageVolume,
        mode: DoseInterpolation,
        p: [f32; 3],
    ) -> Option<f32> {
        let v = self.voxel(p);
        self.inside(v).then(|| self.sample(volume, mode, v))
    }

    /// Continuous voxel coordinates of the patient point `p`.
    #[inline]
    fn voxel(&self, p: [f32; 3]) -> [f32; 3] {
        let off = [
            p[0] - self.origin[0],
            p[1] - self.origin[1],
            p[2] - self.origin[2],
        ];
        self.voxel_step(off)
    }

    /// Voxel-coordinate change for the patient-space displacement `d`.
    #[inline]
    fn voxel_step(&self, d: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|k| dot3(d, self.dirs[k]) / self.spacing[k])
    }

    /// Whether grid coordinates `v` lie inside the footprint.
    #[inline]
    fn inside(&self, v: [f32; 3]) -> bool {
        (0..3).all(|k| v[k] >= self.bounds[k].0 && v[k] < self.bounds[k].1)
    }

    /// Dose at voxel coordinates `v` inside the footprint, trilinear or
    /// nearest-neighbour per `mode`. `v` is clamped onto the outermost voxel
    /// centres, which covers the footprint's edge (and a single-plane dose,
    /// `n = 1`).
    #[inline]
    fn sample(&self, vol: &ImageVolume, mode: DoseInterpolation, v: [f32; 3]) -> f32 {
        // mm along the normal -> fractional slice, linear between slices.
        let v = [v[0], v[1], self.geometry.mm_to_slot(v[2])];
        let v: [f32; 3] =
            std::array::from_fn(|k| v[k].clamp(0.0, self.n[k].saturating_sub(1) as f32));
        match (vol.data.as_slice(), mode) {
            (Some(data), DoseInterpolation::Linear) => {
                ContiguousSampler { data, n: self.n }.trilinear(v)
            }
            (Some(data), DoseInterpolation::Nearest) => {
                ContiguousSampler { data, n: self.n }.nearest(v)
            }
            (None, _) => dose_sample(vol, mode, v[2], v[1], v[0]),
        }
    }

    /// The eight patient-space corners of the footprint; corner `c` sits at the
    /// high end of axis `k` when bit `k` of `c` is set.
    pub(in crate::ui::mpr_viewer) fn footprint_corners(&self) -> [[f32; 3]; 8] {
        std::array::from_fn(|c| {
            let at: [f32; 3] = std::array::from_fn(|k| {
                let idx = if c & (1 << k) != 0 {
                    self.bounds[k].1
                } else {
                    self.bounds[k].0
                };
                idx * self.spacing[k]
            });
            std::array::from_fn(|i| {
                self.origin[i]
                    + at[0] * self.dirs[0][i]
                    + at[1] * self.dirs[1][i]
                    + at[2] * self.dirs[2][i]
            })
        })
    }

    /// Texel range `[start, end)` of a row whose voxel coordinates run
    /// `a + i·b` that lies inside the footprint, limited to `[0, w)`.
    fn row_span(&self, a: [f32; 3], b: [f32; 3], w: usize) -> Option<(usize, usize)> {
        let (mut lo, mut hi) = (0.0_f32, w as f32);
        for k in 0..3 {
            let (min, max) = self.bounds[k];
            if b[k].abs() < 1e-9 {
                if a[k] < min || a[k] >= max {
                    return None;
                }
                continue;
            }
            let (t1, t2) = ((min - a[k]) / b[k], (max - a[k]) / b[k]);
            lo = lo.max(t1.min(t2));
            hi = hi.min(t1.max(t2));
        }
        let (start, end) = (
            lo.ceil().max(0.0) as usize,
            (hi.ceil().max(0.0) as usize).min(w),
        );
        (start < end).then_some((start, end))
    }
}

/// Trilinear sampler reading the dose grid's contiguous voxel buffer directly.
struct ContiguousSampler<'a> {
    data: &'a [f32],
    n: [usize; 3],
}

impl ContiguousSampler<'_> {
    /// Sample at voxel coordinates `v` already clamped onto the voxel centres.
    #[inline]
    fn trilinear(&self, v: [f32; 3]) -> f32 {
        let [nc, nr, nz] = self.n;
        let (c0, r0, z0) = (v[0] as usize, v[1] as usize, v[2] as usize);
        let (c1, r1, z1) = (
            (c0 + 1).min(nc - 1),
            (r0 + 1).min(nr - 1),
            (z0 + 1).min(nz - 1),
        );
        let (tc, tr, tz) = (v[0] - c0 as f32, v[1] - r0 as f32, v[2] - z0 as f32);
        let at = |z: usize, r: usize, c: usize| self.data[(z * nr + r) * nc + c];
        let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let plane = |z: usize| {
            lerp(
                lerp(at(z, r0, c0), at(z, r0, c1), tc),
                lerp(at(z, r1, c0), at(z, r1, c1), tc),
                tr,
            )
        };
        lerp(plane(z0), plane(z1), tz)
    }

    /// The stored value of the voxel nearest to `v` (already clamped onto the
    /// voxel centres, so rounding stays in range).
    #[inline]
    fn nearest(&self, v: [f32; 3]) -> f32 {
        let [nc, nr, _] = self.n;
        let [c, r, z] = v.map(|x| x.round() as usize);
        self.data[(z * nr + r) * nc + c]
    }
}

/// Render the dose wash as a transparent RGBA layer of `size = [w, h]` texels.
///
/// The sample point of texel `(i, j)` (at its centre) is the affine
/// `p00 + i·step_x + j·step_y` in patient mm, so the layer can be laid out at
/// screen resolution independently of the image grid underneath. Texels outside
/// the dose grid or below the display threshold stay fully transparent.
///
/// Sampling is trilinear or nearest-neighbour per `dose.interpolation`. Each
/// row only visits the texels inside the grid's footprint, computed up front,
/// so the parts of the layer without dose cost nothing.
pub(in crate::ui::mpr_viewer) fn render_dose_layer(
    dose: &DoseOverlayParams,
    size: [usize; 2],
    p00: [f32; 3],
    step_x: [f32; 3],
    step_y: [f32; 3],
) -> egui::ColorImage {
    let [w, h] = size;
    let grid = DoseGridMap::new(dose);
    let v00 = grid.voxel(p00);
    let vx = grid.voxel_step(step_x);
    let vy = grid.voxel_step(step_y);

    let mut pixels = vec![egui::Color32::TRANSPARENT; w * h];
    pixels
        .par_chunks_mut(w.max(1))
        .enumerate()
        .for_each(|(j, row)| {
            let jf = j as f32;
            let a: [f32; 3] = std::array::from_fn(|k| v00[k] + jf * vy[k]);
            let Some((start, end)) = grid.row_span(a, vx, w) else {
                return;
            };
            for (i, px) in row.iter_mut().enumerate().take(end).skip(start) {
                let fi = i as f32;
                let v = std::array::from_fn(|k| a[k] + fi * vx[k]);
                let val = grid.sample(&dose.volume, dose.interpolation, v);
                if let Some(c) = dose_value_color(dose, val) {
                    *px = c;
                }
            }
        });
    egui::ColorImage {
        size,
        pixels,
        source_size: egui::vec2(w as f32, h as f32),
    }
}

/// Composite a single dose-wash pixel over `base` for the patient-space point
/// `patient_mm`, sampling the dose like the MPR dose layer (trilinear, or
/// nearest-neighbour when the user chose it). Used by
/// views that bake the wash into their image — e.g. the MLC beam-plane view.
/// Returns `base` unchanged when the point falls outside the dose grid's
/// footprint or below the display threshold.
pub(in crate::ui::mpr_viewer) fn composite_dose_wash_pixel(
    base: egui::Color32,
    dose: &DoseOverlayParams,
    patient_mm: [f32; 3],
) -> egui::Color32 {
    let grid = DoseGridMap::new(dose);
    let v = grid.voxel(patient_mm);
    if !grid.inside(v) {
        return base;
    }
    match dose_value_color(dose, grid.sample(&dose.volume, dose.interpolation, v)) {
        Some(c) => blend_dose_pixel(base, c),
        None => base,
    }
}

/// The dose-wash colour for the dose value `val` (Gy), or `None` below the
/// display threshold or at zero opacity.
#[inline]
fn dose_value_color(dose: &DoseOverlayParams, val: f32) -> Option<egui::Color32> {
    // Pixels below the minimum display threshold are transparent.
    let (d_min, d_max) = dose.display_range;
    if val < d_min {
        return None;
    }
    let d_range = (d_max - d_min).max(1e-6);

    let color = if !dose.dose_stops.is_empty() {
        interpolate_dose_stop_color(val, &dose.dose_stops, dose.alpha)
    } else {
        let t = ((val - d_min) / d_range).clamp(0.0, 1.0);
        dose.colormap.map(t, dose.alpha)
    };

    (color.a() != 0).then_some(color)
}

/// Linearly interpolate an RGBA colour from the configured dose-wash stops.
fn interpolate_dose_stop_color(dose_gy: f32, stops: &[DoseColorStop], alpha: f32) -> egui::Color32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0) as u8;

    if stops.len() == 1 {
        let c = stops[0].color;
        return egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a);
    }

    // Clamp to the stop range.
    if dose_gy <= stops[0].dose_gy {
        let c = stops[0].color;
        return egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a);
    }
    if dose_gy >= stops[stops.len() - 1].dose_gy {
        let c = stops[stops.len() - 1].color;
        return egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a);
    }

    // Find the bracket.
    for i in 0..stops.len() - 1 {
        let lo = &stops[i];
        let hi = &stops[i + 1];
        if dose_gy >= lo.dose_gy && dose_gy <= hi.dose_gy {
            let span = (hi.dose_gy - lo.dose_gy).max(1e-6);
            let t = (dose_gy - lo.dose_gy) / span;
            let r = (lo.color.r() as f32 + t * (hi.color.r() as f32 - lo.color.r() as f32)) as u8;
            let g = (lo.color.g() as f32 + t * (hi.color.g() as f32 - lo.color.g() as f32)) as u8;
            let b = (lo.color.b() as f32 + t * (hi.color.b() as f32 - lo.color.b() as f32)) as u8;
            return egui::Color32::from_rgba_unmultiplied(r, g, b, a);
        }
    }

    egui::Color32::TRANSPARENT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::overlay::Colormap;
    use std::sync::Arc;

    /// A 1×1×2 binary dose grid, 0 Gy then 1 Gy along the column axis.
    fn binary_dose(interpolation: DoseInterpolation) -> DoseOverlayParams {
        let data = ndarray::Array3::from_shape_vec((1, 1, 2), vec![0.0, 1.0]).unwrap();
        DoseOverlayParams {
            volume: Arc::new(ImageVolume::uniform(
                data,
                (1.0, 1.0, 1.0),
                [0.0; 3],
                Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
                Some("RTDOSE".to_owned()),
            )),
            iop: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            alpha: 1.0,
            display_range: (0.0, 1.0),
            colormap: Colormap::Hot,
            dose_stops: Arc::new(Vec::new()),
            interpolation,
        }
    }

    /// Nearest never invents a value between the stored ones; trilinear does.
    #[test]
    fn nearest_sampling_keeps_binary_dose_binary() {
        let near = binary_dose(DoseInterpolation::Nearest);
        let lin = binary_dose(DoseInterpolation::Linear);
        let grid = DoseGridMap::new(&near);
        for c in [-0.5_f32, 0.0, 0.25, 0.49, 0.51, 0.75, 1.0, 1.49] {
            let want = if c < 0.5 { 0.0 } else { 1.0 };
            let v = [c, 0.0, 0.0];
            assert_eq!(
                grid.sample(&near.volume, near.interpolation, v),
                want,
                "c={c}"
            );
            assert_eq!(
                dose_sample(&near.volume, near.interpolation, 0.0, 0.0, c),
                want,
                "c={c}"
            );
        }
        let mid = grid.sample(&lin.volume, lin.interpolation, [0.5, 0.0, 0.0]);
        assert!((mid - 0.5).abs() < 1e-6, "trilinear midpoint {mid}");
        assert!((dose_sample(&lin.volume, lin.interpolation, 0.0, 0.0, 0.5) - 0.5).abs() < 1e-6);
    }

    /// The point readout covers exactly the wash's footprint — half a voxel
    /// past the outer centres — and holds the edge value there instead of
    /// fading towards zero.
    #[test]
    fn point_dose_matches_the_wash_footprint() {
        let dose = binary_dose(DoseInterpolation::Linear);
        let grid = DoseGridMap::from_grid(&dose.volume, dose.iop);
        let at = |x: f32| grid.dose_at(&dose.volume, dose.interpolation, [x, 0.0, 0.0]);
        assert_eq!(at(-0.5), Some(0.0));
        assert_eq!(at(1.4), Some(1.0));
        assert_eq!(at(-0.6), None);
        assert_eq!(at(1.5), None);
        assert_eq!(
            grid.dose_at(&dose.volume, dose.interpolation, [0.0, 0.6, 0.0]),
            None
        );
    }

    /// On an uneven dose grid the wash samples each slice at its own offset
    /// and blends between slices by true mm distance.
    #[test]
    fn uneven_dose_grid_samples_by_mm() {
        let data = ndarray::Array3::from_shape_vec((3, 1, 1), vec![0.0, 1.0, 4.0]).unwrap();
        let geometry = VolumeGeometry::from_positions(&[0.0, 1.0, 3.0], 1.0, 1.0).unwrap();
        let volume = ImageVolume::with_geometry(
            data,
            geometry,
            [0.0; 3],
            Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            Some("RTDOSE".to_owned()),
        );
        let grid = DoseGridMap::from_grid(&volume, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let at = |z: f32| grid.dose_at(&volume, DoseInterpolation::Linear, [0.0, 0.0, z]);
        assert_eq!(at(1.0), Some(1.0));
        assert_eq!(at(2.0), Some(2.5));
        assert_eq!(at(3.0), Some(4.0));
        // Footprint: half the end steps beyond the outer slices.
        assert_eq!(at(-0.6), None);
        assert_eq!(at(3.9), Some(4.0));
        assert_eq!(at(4.0), None);
    }

    /// Switching the mode must invalidate every cached wash.
    #[test]
    fn signature_depends_on_interpolation() {
        let a = binary_dose(DoseInterpolation::Linear);
        let mut b = a.clone();
        b.interpolation = DoseInterpolation::Nearest;
        assert_ne!(a.signature(), b.signature());
    }
}
