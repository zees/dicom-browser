// ---------------------------------------------------------------------------
// Cumulative Dose-Volume Histogram (DVH) computation.
//
// The DVH sampling lattice is deliberately *decoupled* from the dose grid.
// Sampling one point per dose voxel centre (the obvious approach) quantizes
// both axes of the histogram at once: a 65 mm³ ROI on a 2.5 mm dose grid holds
// only ~4 voxel centres, so the volume axis can take just the fractions
// 1, ¾, ½, ¼, 0 and the dose axis only 4 distinct values — the curve collapses
// into three steps. Making the *dose* grid finer is not the fix; its resolution
// is fixed by the RTDOSE object the TPS wrote, and resampling it would add
// interpolation, not information.
//
// Instead each dose voxel inside the structure's bounding box is subdivided
// into `fx × fy × fz` sub-samples, with the factors chosen per structure from
// its analytic mesh volume so a small ROI is sampled finely and a large one
// stays at one sample per voxel. Dose is read at each sub-sample with the
// user's Dose interpolation setting, as the dose wash and the hover readouts
// read it: trilinear (default) treats the grid as samples of a smooth dose and
// removes the dose-axis quantization; nearest treats every voxel as a box of
// constant dose — what a synthetic or voxelised dose means, where trilinear
// would erode each isodose by half a voxel. Restricting the loop to the mesh's
// index box (it used to walk the entire dose grid for every structure) more
// than pays for the extra samples.
//
// The plot pane renders one curve per structure.
// ---------------------------------------------------------------------------

use rayon::prelude::*;

use crate::config::DoseInterpolation;
use crate::model::ImageVolume;

use super::geometry::{cross3, dot3, normalize3};
use super::slice_extraction::dose_sample;
use super::structure_mesh::{StructureMesh, point_in_mesh};

/// The DVH pane's per-structure caches and display toggles.
///
/// Both caches are keyed by structure index — `cache[i]` belongs to
/// `MprViewer::structures[i]` — but are grown lazily, to the structure count,
/// only once the DVH pane is shown. They are cleared whenever the structures
/// are replaced or the dose changes (`MprViewer::invalidate_dvh_cache`), so a
/// stale index never outlives the list it was computed for.
pub(super) struct DvhState {
    /// Cumulative DVH per structure.
    pub(super) cache: Vec<Option<Dvh>>,
    /// Conformity metrics per structure, filled lazily for the DVH-selected
    /// prescription targets. Outer `None`: not computed yet; inner `None`:
    /// computed, but the target misses the dose grid. Keyed and cleared like
    /// `cache`.
    pub(super) conformity: Vec<Option<Option<super::conformity::Conformity>>>,
    /// Set when the caches should be discarded (structures or dose changed).
    pub(super) dirty: bool,
    /// When `true`, the DVH tooltip sorts entries alphabetically by name.
    /// When `false` (default), sorts by volume fraction at cursor (largest first).
    pub(super) sort_alphabetical: bool,
    /// When `true`, the DVH plot labels its dose axis in absolute Gy.
    /// When `false` (default), as a percentage of the maximum dose.
    pub(super) dose_axis_gy: bool,
}

impl Default for DvhState {
    fn default() -> Self {
        Self {
            cache: Vec::new(),
            conformity: Vec::new(),
            dirty: true,
            sort_alphabetical: false,
            dose_axis_gy: false,
        }
    }
}

/// One cumulative DVH curve.
pub(super) struct Dvh {
    /// `(dose_gy, volume_fraction)` pairs. Sorted by ascending dose.
    /// `volume_fraction` is monotonically non-increasing and in `[0, 1]`.
    pub(super) points: Vec<(f32, f32)>,
    /// Analytic closed-surface volume of the structure mesh in mm³ — the same
    /// number the ROI table shows via `structure_volume_mm3`. Kept as the
    /// reference the sampling tests below check against, even though no pane
    /// displays it any more.
    #[allow(dead_code)]
    pub(super) total_volume_mm3: f32,
    /// Volume actually integrated, i.e. the part of the structure that lies
    /// inside the dose grid (mm³). Below `total_volume_mm3` when the ROI
    /// extends past the dose grid, in which case the curve describes only that
    /// sub-volume. Test-only reader, as above.
    #[allow(dead_code)]
    pub(super) sampled_volume_mm3: f32,
    /// Maximum dose value encountered inside the structure (Gy).
    pub(super) max_dose_gy: f32,
}

/// Tunables of the sampling lattice. Split out so tests can force cheap,
/// deterministic settings without touching the shipped constants.
#[derive(Clone, Copy)]
pub(super) struct DvhParams {
    /// Interior sample count aimed for when picking the subdivision factors.
    pub(super) target_samples: u64,
    /// Never subdivide finer than this. A large ROI's mesh is reconstructed
    /// from a ~1 mm SDF grid, so sampling below this only resolves
    /// reconstruction error, not anatomy. (Small ROIs get a finer mesh; at
    /// this floor a 3 mm sphere still gets ~1000 samples, within ~2 %.)
    pub(super) min_sub_spacing_mm: f32,
    /// Per-axis subdivision cap.
    pub(super) max_factor: u32,
    /// Hard budget on the total sample count over the whole index box, so a
    /// large ROI can never stall the UI thread.
    pub(super) max_total_samples: u64,
    /// Histogram bin count.
    pub(super) bins: usize,
}

impl Default for DvhParams {
    fn default() -> Self {
        Self {
            // 50 k interior samples resolves the surface to well under the
            // mesh's own ~1 mm reconstruction error, and measures within 2 %
            // of the analytic DVH. Doubling it doubles the UI-thread cost for
            // an accuracy gain the mesh cannot back up.
            target_samples: 50_000,
            min_sub_spacing_mm: 0.25,
            max_factor: 8,
            max_total_samples: 2_000_000,
            bins: 1024,
        }
    }
}

/// The dose grid's orthonormal basis with its origin already shifted into the
/// mesh frame, so `index_to_world` lands directly in mesh coordinates.
pub(super) struct DoseFrame {
    origin_rel: [f32; 3],
    /// `iop[0..3]` — direction of increasing column index `i`, step `dx`.
    pub(super) col_dir: [f32; 3],
    /// `iop[3..6]` — direction of increasing row index `j`, step `dy`.
    row_dir: [f32; 3],
    /// Slice normal — direction of increasing slice index `k`, step `dz`.
    normal: [f32; 3],
    pub(super) dx: f32,
    dy: f32,
    dz: f32,
}

impl DoseFrame {
    pub(super) fn new(
        dose: &ImageVolume,
        dose_iop: [f32; 6],
        mesh_frame_origin: [f32; 3],
    ) -> Option<Self> {
        // A uniform lattice only: callers resample a non-uniform dose grid
        // first (`ImageVolume::uniform_resampled`).
        let (dz, dy, dx) = dose.geometry.uniform_spacing()?;
        if dx.abs() < 1e-6 || dy.abs() < 1e-6 || dz.abs() < 1e-6 {
            return None;
        }
        // Normalize the direction cosines so `world_to_index` is the exact
        // inverse of `index_to_world`. They are unit by spec; a non-unit pair
        // would otherwise place samples at silently wrong positions.
        let col_dir = normalize3([dose_iop[0], dose_iop[1], dose_iop[2]]);
        let row_dir = normalize3([dose_iop[3], dose_iop[4], dose_iop[5]]);
        let normal = normalize3(cross3(col_dir, row_dir));
        if dot3(normal, normal) < 0.5 {
            return None; // degenerate / parallel cosines
        }
        Some(Self {
            origin_rel: [
                dose.origin[0] - mesh_frame_origin[0],
                dose.origin[1] - mesh_frame_origin[1],
                dose.origin[2] - mesh_frame_origin[2],
            ],
            col_dir,
            row_dir,
            normal,
            dx,
            dy,
            dz,
        })
    }

    #[inline]
    pub(super) fn index_to_world(&self, cf: f32, rf: f32, zf: f32) -> [f32; 3] {
        let a = cf * self.dx;
        let b = rf * self.dy;
        let c = zf * self.dz;
        [
            self.origin_rel[0] + a * self.col_dir[0] + b * self.row_dir[0] + c * self.normal[0],
            self.origin_rel[1] + a * self.col_dir[1] + b * self.row_dir[1] + c * self.normal[1],
            self.origin_rel[2] + a * self.col_dir[2] + b * self.row_dir[2] + c * self.normal[2],
        ]
    }

    /// Inverse of [`Self::index_to_world`], returning `(cf, rf, zf)`.
    fn world_to_index(&self, p: [f32; 3]) -> [f32; 3] {
        let off = [
            p[0] - self.origin_rel[0],
            p[1] - self.origin_rel[1],
            p[2] - self.origin_rel[2],
        ];
        [
            dot3(off, self.col_dir) / self.dx,
            dot3(off, self.row_dir) / self.dy,
            dot3(off, self.normal) / self.dz,
        ]
    }
}

/// Inclusive dose-voxel index range covering the mesh, clamped to the grid.
pub(super) struct IndexBox {
    pub(super) i0: usize,
    pub(super) i1: usize,
    pub(super) j0: usize,
    pub(super) j1: usize,
    pub(super) k0: usize,
    pub(super) k1: usize,
}

impl IndexBox {
    pub(super) fn voxels(&self) -> u64 {
        (self.i1 - self.i0 + 1) as u64
            * (self.j1 - self.j0 + 1) as u64
            * (self.k1 - self.k0 + 1) as u64
    }

    /// Grow by one voxel on every side, staying inside the grid. Used for the
    /// max-dose scan: a sub-sample in voxel `i` spans `[i-0.5, i+0.5]`, so
    /// trilinear interpolation reaches corners `i-1 ..= i+1`.
    fn dilated(&self, nz: usize, nr: usize, nc: usize) -> IndexBox {
        IndexBox {
            i0: self.i0.saturating_sub(1),
            i1: (self.i1 + 1).min(nc - 1),
            j0: self.j0.saturating_sub(1),
            j1: (self.j1 + 1).min(nr - 1),
            k0: self.k0.saturating_sub(1),
            k1: (self.k1 + 1).min(nz - 1),
        }
    }
}

/// Project the mesh AABB into dose index space and clamp it to the grid.
/// `None` when the structure lies entirely outside the dose grid.
///
/// The AABB is already in the mesh frame and `frame.origin_rel` is already
/// shifted into it — neither may be shifted again.
pub(super) fn mesh_index_box(
    mesh: &StructureMesh,
    dose: &ImageVolume,
    frame: &DoseFrame,
) -> Option<IndexBox> {
    let (lo, hi) = mesh.aabb();
    if !lo.iter().chain(hi.iter()).all(|v| v.is_finite()) {
        return None;
    }

    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for corner in 0..8 {
        let p = [
            if corner & 1 == 0 { lo[0] } else { hi[0] },
            if corner & 2 == 0 { lo[1] } else { hi[1] },
            if corner & 4 == 0 { lo[2] } else { hi[2] },
        ];
        let idx = frame.world_to_index(p);
        for ax in 0..3 {
            min[ax] = min[ax].min(idx[ax]);
            max[ax] = max[ax].max(idx[ax]);
        }
    }

    // A sub-sample lattice for voxel `n` spans `[n-0.5, n+0.5]`, so round the
    // range out by half a voxel (plus a slack voxel for float safety).
    let range = |lo: f32, hi: f32, n: usize| -> Option<(usize, usize)> {
        let a = (lo - 1.5).floor();
        let b = (hi + 1.5).ceil();
        if b < 0.0 || a > (n - 1) as f32 {
            return None;
        }
        let a = a.max(0.0) as usize;
        let b = (b.min((n - 1) as f32) as usize).max(a);
        Some((a, b))
    };

    let (i0, i1) = range(min[0], max[0], dose.cols())?;
    let (j0, j1) = range(min[1], max[1], dose.rows())?;
    let (k0, k1) = range(min[2], max[2], dose.n_slices())?;
    Some(IndexBox {
        i0,
        i1,
        j0,
        j1,
        k0,
        k1,
    })
}

/// Per-axis subdivision factors `[fx, fy, fz]` for the column, row and slice
/// axes, chosen so the structure receives roughly `target_samples` interior
/// samples. Never returns a factor below 1, so the lattice is never coarser
/// than one sample per dose voxel — a large ROI cannot regress.
pub(super) fn choose_subdivision(
    mesh_volume_mm3: f32,
    spacing: (f32, f32, f32),
    box_voxels: u64,
    p: &DvhParams,
) -> [u32; 3] {
    let (dz, dy, dx) = spacing;
    if !mesh_volume_mm3.is_finite() || mesh_volume_mm3 <= 0.0 || p.target_samples == 0 {
        return [1, 1, 1];
    }

    let s_target = (mesh_volume_mm3 / p.target_samples as f32)
        .cbrt()
        .max(p.min_sub_spacing_mm);
    let factor = |sp: f32| -> u32 {
        (sp.abs() / s_target)
            .ceil()
            .max(1.0)
            .min(p.max_factor as f32) as u32
    };
    let mut f = [factor(dx), factor(dy), factor(dz)];

    // Stay inside the hard sample budget by trimming the largest factor first.
    while box_voxels.saturating_mul((f[0] * f[1] * f[2]) as u64) > p.max_total_samples
        && f.iter().any(|&v| v > 1)
    {
        let worst = (0..3).max_by_key(|&ax| f[ax]).expect("non-empty");
        f[worst] -= 1;
    }
    f
}

/// Build a DVH from a single dose overlay. `mesh_frame_origin` is the CT
/// volume's `ImagePositionPatient` — RT structure contours and the resulting
/// mesh are stored relative to it (see `rtstruct_worker::materialize_structures`),
/// so dose voxel positions must be shifted into the same frame before the
/// inside-mesh test.
pub(super) fn compute_dvh(
    mesh: &StructureMesh,
    dose: &ImageVolume,
    dose_iop: [f32; 6],
    mesh_frame_origin: [f32; 3],
    mode: DoseInterpolation,
) -> Dvh {
    compute_dvh_with_params(
        mesh,
        dose,
        dose_iop,
        mesh_frame_origin,
        mode,
        &DvhParams::default(),
    )
}

fn empty_dvh() -> Dvh {
    Dvh {
        points: Vec::new(),
        total_volume_mm3: 0.0,
        sampled_volume_mm3: 0.0,
        max_dose_gy: 0.0,
    }
}

#[tracing::instrument(name = "dvh", skip_all)]
pub(super) fn compute_dvh_with_params(
    mesh: &StructureMesh,
    dose: &ImageVolume,
    dose_iop: [f32; 6],
    mesh_frame_origin: [f32; 3],
    mode: DoseInterpolation,
    p: &DvhParams,
) -> Dvh {
    // The DVH is a derived quantity: an uneven dose grid (non-uniform
    // GridFrameOffsetVector) is sampled through a uniform resampling of it,
    // linear in mm along the normal (plan-76 §3.5).
    let resampled = dose.uniform_resampled();
    let dose = resampled.as_ref().unwrap_or(dose);
    let Some(spacing) = dose.geometry.uniform_spacing() else {
        return empty_dvh();
    };
    let nz = dose.n_slices();
    let nr = dose.rows();
    let nc = dose.cols();
    if nz == 0 || nr == 0 || nc == 0 || p.bins == 0 {
        return empty_dvh();
    }

    let Some(frame) = DoseFrame::new(dose, dose_iop, mesh_frame_origin) else {
        return empty_dvh();
    };
    let Some(bbox) = mesh_index_box(mesh, dose, &frame) else {
        return empty_dvh();
    };

    // Fixed bin grid, so the histogram can be accumulated in one parallel pass
    // instead of collecting every inside dose into a (potentially multi-million
    // element) vector. The scan is over the dilated box because trilinear
    // interpolation reaches one voxel past each face.
    let scan = bbox.dilated(nz, nr, nc);
    let mut box_max_gy = 0.0_f32;
    for k in scan.k0..=scan.k1 {
        let slice = dose.axial_slice(k);
        for j in scan.j0..=scan.j1 {
            for i in scan.i0..=scan.i1 {
                let v = slice[[j, i]];
                if v.is_finite() && v > box_max_gy {
                    box_max_gy = v;
                }
            }
        }
    }
    let box_max_gy = box_max_gy.max(1e-6);

    let [fx, fy, fz] = choose_subdivision(mesh.voxel_mm3, spacing, bbox.voxels(), p);
    let (inv_fx, inv_fy, inv_fz) = (1.0 / fx as f32, 1.0 / fy as f32, 1.0 / fz as f32);

    let bins = p.bins;
    let bin_scale = bins as f32 / box_max_gy;
    let max_c = (nc - 1) as f32;
    let max_r = (nr - 1) as f32;
    let max_z = (nz - 1) as f32;

    // One sub-sample plane per (slice, z-subdivision) pair.
    let n_planes = (bbox.k1 - bbox.k0 + 1) * fz as usize;
    type Acc = (Vec<u32>, u64, f32);
    let init = || -> Acc { (vec![0_u32; bins], 0_u64, 0.0_f32) };

    let (hist, n_inside, max_inside) = (0..n_planes)
        .into_par_iter()
        .fold(init, |mut acc: Acc, plane| {
            let k = bbox.k0 + plane / fz as usize;
            let sz = plane % fz as usize;
            // Sub-voxel centres: at f = 1 this is exactly the voxel centre, so
            // the lattice degrades gracefully to the old behaviour.
            let zf = k as f32 - 0.5 + (sz as f32 + 0.5) * inv_fz;
            let zc = zf.clamp(0.0, max_z);
            for j in bbox.j0..=bbox.j1 {
                for sy in 0..fy as usize {
                    let rf = j as f32 - 0.5 + (sy as f32 + 0.5) * inv_fy;
                    let rc = rf.clamp(0.0, max_r);
                    for i in bbox.i0..=bbox.i1 {
                        for sx in 0..fx as usize {
                            let cf = i as f32 - 0.5 + (sx as f32 + 0.5) * inv_fx;
                            if !point_in_mesh(mesh, frame.index_to_world(cf, rf, zf)) {
                                continue;
                            }
                            // Clamp into the voxel-centre hull: the sampler
                            // returns 0 outside by design, which would bias the
                            // half-voxel skirt at the ROI boundary low.
                            let d = dose_sample(dose, mode, zc, rc, cf.clamp(0.0, max_c));
                            let d = if d.is_finite() { d.max(0.0) } else { 0.0 };
                            let idx = ((d * bin_scale) as usize).min(bins - 1);
                            acc.0[idx] += 1;
                            acc.1 += 1;
                            if d > acc.2 {
                                acc.2 = d;
                            }
                        }
                    }
                }
            }
            acc
        })
        .reduce(init, |mut a: Acc, b: Acc| {
            for (x, y) in a.0.iter_mut().zip(b.0.iter()) {
                *x += *y;
            }
            a.1 += b.1;
            a.2 = a.2.max(b.2);
            a
        });

    if n_inside == 0 {
        return empty_dvh();
    }

    let sub_voxel_mm3 = {
        let (dz, dy, dx) = spacing;
        (dz * dy * dx).abs() / (fx as u64 * fy as u64 * fz as u64) as f32
    };
    let max_dose_gy = max_inside.max(1e-6);

    // Cumulative from the top: cum[i] = samples with dose >= bin_i_lower_edge.
    let mut cum: Vec<u64> = vec![0; bins + 1];
    for i in (0..bins).rev() {
        cum[i] = cum[i + 1] + hist[i] as u64;
    }

    // Emit up to one past the highest occupied bin; the tail is all zeros.
    let hi = hist.iter().rposition(|&c| c > 0).unwrap_or(0);
    let bin_width = box_max_gy / bins as f32;
    let inv_total = 1.0 / n_inside as f32;
    let mut points: Vec<(f32, f32)> = (0..=(hi + 1).min(bins))
        .map(|i| (i as f32 * bin_width, cum[i] as f32 * inv_total))
        .collect();
    // Terminate at the exact maximum so the plot's clamp-beyond-the-last-point
    // behaviour stays physically correct. Keep x strictly ascending.
    if points.last().is_none_or(|&(x, _)| max_dose_gy > x) {
        points.push((max_dose_gy, 0.0));
    }

    Dvh {
        points,
        total_volume_mm3: mesh.voxel_mm3,
        sampled_volume_mm3: n_inside as f32 * sub_voxel_mm3,
        max_dose_gy,
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::mpr_viewer::structure_mesh::synthetic_sphere_mesh;
    use ndarray::Array3;

    const IDENTITY_IOP: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// Cheap params: keeps a test in the tens-of-ms range.
    fn test_params() -> DvhParams {
        DvhParams {
            target_samples: 20_000,
            ..DvhParams::default()
        }
    }

    /// Dose grid holding the linear field `base + grad · p` (patient mm), with
    /// identity IOP so voxel `[k, j, i]` sits at `origin + (i·dx, j·dy, k·dz)`.
    fn linear_dose(
        origin: [f32; 3],
        spacing: (f32, f32, f32),
        dims: (usize, usize, usize),
        grad: [f32; 3],
        base: f32,
    ) -> ImageVolume {
        let (dz, dy, dx) = spacing;
        let (nz, nr, nc) = dims;
        let mut data = Array3::<f32>::zeros((nz, nr, nc));
        for k in 0..nz {
            for j in 0..nr {
                for i in 0..nc {
                    let p = [
                        origin[0] + i as f32 * dx,
                        origin[1] + j as f32 * dy,
                        origin[2] + k as f32 * dz,
                    ];
                    data[[k, j, i]] = base + grad[0] * p[0] + grad[1] * p[1] + grad[2] * p[2];
                }
            }
        }
        ImageVolume::uniform(
            data,
            spacing,
            origin,
            Some(IDENTITY_IOP),
            Some("RTDOSE".to_string()),
        )
    }

    /// A dose grid comfortably bracketing a sphere at `center` of `radius`,
    /// with `pad` extra voxels on every side.
    fn dose_for_sphere(
        center: [f32; 3],
        radius: f32,
        spacing: (f32, f32, f32),
        pad: usize,
        grad: [f32; 3],
        base: f32,
    ) -> ImageVolume {
        let (dz, dy, dx) = spacing;
        let origin = [
            center[0] - radius - pad as f32 * dx,
            center[1] - radius - pad as f32 * dy,
            center[2] - radius - pad as f32 * dz,
        ];
        let span = |sp: f32| (2.0 * radius / sp).ceil() as usize + 2 * pad + 3;
        linear_dose(origin, spacing, (span(dz), span(dy), span(dx)), grad, base)
    }

    /// Pure-x gradient, the field the analytic spherical-cap DVH assumes.
    fn x_grad(a: f32) -> [f32; 3] {
        [a, 0.0, 0.0]
    }

    /// Exact cumulative DVH of a linear dose gradient `d = a·x` over a sphere
    /// of radius `R` centred at `x0`: with `t = (d/a − x0)/R ∈ [−1, 1]`, the
    /// fraction of volume receiving at least `d` is `(2 − 3t + t³)/4`.
    fn analytic_cap_fraction(dose_gy: f32, gradient: f32, x0: f32, radius: f32) -> f32 {
        let t = ((dose_gy / gradient) - x0) / radius;
        if t <= -1.0 {
            return 1.0;
        }
        if t >= 1.0 {
            return 0.0;
        }
        (2.0 - 3.0 * t + t * t * t) / 4.0
    }

    fn assert_monotone(d: &Dvh) {
        assert!(!d.points.is_empty(), "empty DVH");
        for w in d.points.windows(2) {
            assert!(w[1].0 >= w[0].0, "dose axis not ascending: {:?}", w);
            assert!(
                w[1].1 <= w[0].1 + 1e-6,
                "volume fraction not non-increasing: {:?}",
                w
            );
        }
    }

    #[test]
    fn sphere_in_linear_gradient_matches_analytic_dvh() {
        let center = [50.0_f32, 60.0, 70.0];
        let radius = 10.0_f32;
        let gradient = 0.05_f32; // Gy per mm
        let mesh = synthetic_sphere_mesh(center, radius, (2.0, 1.0, 1.0), 41, 96);
        let dose = dose_for_sphere(center, radius, (2.5, 2.5, 2.5), 3, x_grad(gradient), 0.0);

        for params in [test_params(), DvhParams::default()] {
            let d = compute_dvh_with_params(
                &mesh,
                &dose,
                IDENTITY_IOP,
                [0.0; 3],
                DoseInterpolation::Linear,
                &params,
            );
            assert_monotone(&d);
            assert!(
                d.points.len() > 200,
                "curve has only {} points — still quantized",
                d.points.len()
            );

            let mut max_dev = 0.0_f32;
            for &(dose_gy, frac) in &d.points {
                let expected = analytic_cap_fraction(dose_gy, gradient, center[0], radius);
                max_dev = max_dev.max((frac - expected).abs());
            }
            assert!(
                max_dev < 0.02,
                "max deviation from analytic spherical-cap DVH is {max_dev} (> 0.02)"
            );
        }
    }

    #[test]
    fn small_structure_dvh_is_not_quantized() {
        // The regression pin: ~65 mm³ ROI on a 3 mm dose grid, which holds
        // fewer than two dose voxels across. Sampling one point per voxel
        // centre gave 3-4 distinct volume fractions — the staircase this
        // change exists to remove.
        //
        // The gradient runs along all three axes on purpose: a pure-x field
        // would cap the achievable dose resolution at the number of distinct
        // sub-sample columns in x (~14 here) and hide what the lattice is
        // actually doing.
        let center = [50.0_f32, 60.0, 70.0];
        let radius = 2.5_f32;
        let mesh = synthetic_sphere_mesh(center, radius, (1.0, 0.5, 0.5), 21, 64);
        let dose = dose_for_sphere(center, radius, (3.0, 3.0, 3.0), 3, [0.05, 0.03, 0.02], 0.0);

        let d = compute_dvh_with_params(
            &mesh,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
            &test_params(),
        );
        assert_monotone(&d);
        assert!(
            d.points.len() > 100,
            "small ROI curve has only {} points",
            d.points.len()
        );
        assert!(
            (d.points[0].1 - 1.0).abs() < 1e-6,
            "curve must start at 100 %, got {}",
            d.points[0].1
        );

        let mut distinct: Vec<u32> = d
            .points
            .iter()
            .map(|&(_, f)| (f * 10_000.0) as u32)
            .collect();
        distinct.sort_unstable();
        distinct.dedup();
        assert!(
            distinct.len() > 20,
            "only {} distinct volume fractions — curve is still a staircase",
            distinct.len()
        );
    }

    #[test]
    fn sampled_volume_matches_analytic_sphere() {
        let center = [50.0_f32, 60.0, 70.0];
        let radius = 10.0_f32;
        let mesh = synthetic_sphere_mesh(center, radius, (2.0, 1.0, 1.0), 41, 96);
        let dose = dose_for_sphere(center, radius, (2.5, 2.5, 2.5), 3, x_grad(0.05), 0.0);

        let d = compute_dvh_with_params(
            &mesh,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
            &test_params(),
        );

        assert!(
            (d.total_volume_mm3 - mesh.voxel_mm3).abs() < 1e-3,
            "total volume must be the analytic mesh volume"
        );
        let ratio = d.sampled_volume_mm3 / mesh.voxel_mm3;
        assert!(
            (0.97..=1.03).contains(&ratio),
            "sampled volume {} mm³ vs mesh {} mm³ (ratio {ratio})",
            d.sampled_volume_mm3,
            mesh.voxel_mm3
        );
        let analytic = (4.0 / 3.0) * std::f32::consts::PI * radius.powi(3);
        let ratio = d.sampled_volume_mm3 / analytic;
        assert!(
            (0.94..=1.06).contains(&ratio),
            "sampled volume {} mm³ vs analytic sphere {analytic} mm³ (ratio {ratio})",
            d.sampled_volume_mm3
        );
    }

    #[test]
    fn dose_grid_padding_does_not_change_dvh() {
        // Pins that the index-box restriction neither drops interior samples
        // nor lets the padding leak into the histogram.
        let center = [50.0_f32, 60.0, 70.0];
        let radius = 8.0_f32;
        let mesh = synthetic_sphere_mesh(center, radius, (2.0, 1.0, 1.0), 33, 96);
        let spacing = (2.5, 2.5, 2.5);
        let params = test_params();

        let tight = dose_for_sphere(center, radius, spacing, 2, x_grad(0.05), 0.0);
        let padded = dose_for_sphere(center, radius, spacing, 32, x_grad(0.05), 0.0);

        let a = compute_dvh_with_params(
            &mesh,
            &tight,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
            &params,
        );
        let b = compute_dvh_with_params(
            &mesh,
            &padded,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
            &params,
        );

        assert!(
            (a.max_dose_gy - b.max_dose_gy).abs() < 1e-3,
            "max dose {} vs {}",
            a.max_dose_gy,
            b.max_dose_gy
        );
        assert_eq!(a.points.len(), b.points.len(), "point counts differ");
        for (pa, pb) in a.points.iter().zip(b.points.iter()) {
            assert!(
                (pa.0 - pb.0).abs() < 1e-3 && (pa.1 - pb.1).abs() < 1e-4,
                "padding changed the curve: {pa:?} vs {pb:?}"
            );
        }
    }

    #[test]
    fn dvh_is_invariant_to_frame_translation() {
        // The "two coordinate frames" pin: shifting the dose origin and the
        // mesh frame origin by the same vector must be a no-op.
        let center = [50.0_f32, 60.0, 70.0];
        let radius = 8.0_f32;
        let mesh = synthetic_sphere_mesh(center, radius, (2.0, 1.0, 1.0), 33, 96);
        let params = test_params();

        let base = dose_for_sphere(center, radius, (2.5, 2.5, 2.5), 3, x_grad(0.05), 0.0);
        let a = compute_dvh_with_params(
            &mesh,
            &base,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
            &params,
        );

        let shift = [137.0_f32, -44.0, 9.0];
        let mut moved = dose_for_sphere(center, radius, (2.5, 2.5, 2.5), 3, x_grad(0.05), 0.0);
        moved.origin = [
            base.origin[0] + shift[0],
            base.origin[1] + shift[1],
            base.origin[2] + shift[2],
        ];
        let b = compute_dvh_with_params(
            &mesh,
            &moved,
            IDENTITY_IOP,
            shift,
            DoseInterpolation::Linear,
            &params,
        );

        assert_eq!(a.points.len(), b.points.len(), "point counts differ");
        for (pa, pb) in a.points.iter().zip(b.points.iter()) {
            assert!(
                (pa.0 - pb.0).abs() < 1e-3 && (pa.1 - pb.1).abs() < 1e-4,
                "frame translation changed the curve: {pa:?} vs {pb:?}"
            );
        }
    }

    #[test]
    fn uniform_dose_gives_step_dvh() {
        // Also catches a missing trilinear edge clamp: boundary samples would
        // otherwise read a blend with the sampler's out-of-grid zero.
        let center = [50.0_f32, 60.0, 70.0];
        let radius = 8.0_f32;
        let mesh = synthetic_sphere_mesh(center, radius, (2.0, 1.0, 1.0), 33, 96);
        let dose = dose_for_sphere(center, radius, (2.5, 2.5, 2.5), 1, [0.0; 3], 10.0);

        let d = compute_dvh_with_params(
            &mesh,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
            &test_params(),
        );
        assert_monotone(&d);
        assert!(
            (d.max_dose_gy - 10.0).abs() < 1e-3,
            "max dose {} != 10.0 — edge samples were blended with out-of-grid zero",
            d.max_dose_gy
        );
        // Every point below the top bin holds the full volume.
        for &(dose_gy, frac) in &d.points {
            if dose_gy < 9.9 {
                assert!(
                    (frac - 1.0).abs() < 1e-6,
                    "uniform dose must hold 100 % up to the step, got {frac} at {dose_gy} Gy"
                );
            }
        }
    }

    #[test]
    fn structure_outside_dose_grid_yields_empty_dvh() {
        let center = [50.0_f32, 60.0, 70.0];
        let radius = 8.0_f32;
        let mesh = synthetic_sphere_mesh(center, radius, (2.0, 1.0, 1.0), 33, 64);
        // Grid placed a metre away along x.
        let dose = dose_for_sphere(
            [center[0] + 1000.0, center[1], center[2]],
            radius,
            (2.5, 2.5, 2.5),
            2,
            x_grad(0.05),
            0.0,
        );

        let d = compute_dvh_with_params(
            &mesh,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
            &test_params(),
        );
        assert!(d.points.is_empty(), "off-grid ROI must produce no curve");
        assert_eq!(d.total_volume_mm3, 0.0);
        assert_eq!(d.sampled_volume_mm3, 0.0);
        assert_eq!(d.max_dose_gy, 0.0);
    }

    #[test]
    fn choose_subdivision_clamps_and_respects_budget() {
        let p = DvhParams::default();
        let spacing = (2.5_f32, 2.5, 2.5);

        // Tiny ROI ⇒ every axis pinned at the cap.
        let f = choose_subdivision(60.0, spacing, 64, &p);
        assert_eq!(f, [p.max_factor; 3], "tiny ROI must saturate the cap");

        // Huge ROI ⇒ one sample per voxel, exactly today's lattice.
        let f = choose_subdivision(3.0e7, spacing, 2_000_000, &p);
        assert_eq!(f, [1, 1, 1], "large ROI must stay at one sample per voxel");

        // Small volume in a big box ⇒ budget wins, factors still ≥ 1.
        let box_voxels = 1_000_000_u64;
        let f = choose_subdivision(100.0, spacing, box_voxels, &p);
        assert!(f.iter().all(|&v| v >= 1), "factors must never drop below 1");
        assert!(
            box_voxels * (f[0] * f[1] * f[2]) as u64 <= p.max_total_samples,
            "budget exceeded with factors {f:?}"
        );

        // Degenerate volumes fall back to the plain lattice.
        assert_eq!(choose_subdivision(0.0, spacing, 64, &p), [1, 1, 1]);
        assert_eq!(choose_subdivision(f32::NAN, spacing, 64, &p), [1, 1, 1]);
    }
}
