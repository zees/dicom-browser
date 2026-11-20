// ---------------------------------------------------------------------------
// Conformity metrics of one target: RTOG CI, Paddick CI and Paddick GI.
//
//   CI_RTOG    = PIV / TV                       (Shaw 1993)
//   CI_Paddick = TV_PIV² / (TV · PIV)           (Paddick 2000, ICRU 91)
//   GI         = PIV₅₀ / PIV                    (Paddick & Lippitz 2006)
//
// TV is the target volume, PIV the prescription isodose volume (everything at
// or above D_Rx, target or not), TV_PIV their overlap, PIV₅₀ the isodose volume
// at half of D_Rx.
//
// A target's DVH yields TV and TV_PIV but not PIV, which is a property of the
// dose grid. This module thresholds the grid at both levels, with the sampling
// lattice of `dvh.rs`: each dose voxel is subdivided into the same per-target
// sub-samples, dose is read with the Dose interpolation setting (trilinear or
// nearest, as the DVH), and a sub-sample counts when it is at or above the
// level. Only voxels the isodose surface actually passes through are
// subdivided — dose within a voxel, trilinear or nearest, is bounded by its
// 3×3×3 neighbourhood, so a voxel whose neighbourhood lies wholly above
// (below) the level is counted whole (skipped). Inside the target's index box every voxel
// is subdivided, so TV, TV_PIV and PIV come from one set of samples:
// TV_PIV ≤ PIV and TV_PIV ≤ TV hold exactly, and Paddick CI never exceeds 1.
//
// PIV is restricted in two ways:
//
// - **BODY.** With an External structure mesh, dose outside it (couch, air) is
//   not counted, except where the target itself lies outside the body. The body
//   test is per dose voxel (centre), not per sub-sample: the body outline sits
//   in low dose, where the error of that coarseness is immaterial.
// - **Localisation.** Only the isodose components (26-connected, at voxel
//   level) that reach into the target count. Another lesion's isodose is its
//   own business, not spill of this target. When a localised component also
//   covers another, *separate* prescription target, the two isodoses have
//   merged and the value cannot be attributed; the metric reports that instead
//   of a number. Nested targets (a boost inside its elective PTV) are not
//   separate — their isodoses belong together by design.
// ---------------------------------------------------------------------------

use std::collections::VecDeque;

use rayon::prelude::*;

use crate::config::DoseInterpolation;
use crate::model::ImageVolume;

use super::dvh::{DoseFrame, DvhParams, IndexBox, choose_subdivision, mesh_index_box};
use super::geometry::normalize3;
use super::slice_extraction::dose_sample;
use super::structure_mesh::{StructureMesh, point_in_mesh, ray_mesh_crossings};

/// Below this share of the target's volume inside the dose grid the metrics
/// describe a different volume than the target and are withheld.
const MIN_TV_IN_GRID: f32 = 0.98;

/// One isodose volume, as seen from one target.
#[derive(Clone, Debug)]
pub(super) struct IsodoseVolume {
    /// Isodose level (Gy).
    pub(super) level_gy: f32,
    /// Volume of the isodose components that reach into the target (mm³).
    pub(super) local_mm3: f32,
    /// The whole isodose volume in the evaluated region, target or not (mm³).
    pub(super) total_mm3: f32,
    /// A localised component touches the boundary of the dose grid, so the
    /// isodose may continue beyond it and `local_mm3` is a lower bound.
    pub(super) reaches_grid_edge: bool,
    /// Structure indices of separate prescription targets the localised
    /// isodose also covers.
    pub(super) merged_with: Vec<usize>,
}

/// Conformity metrics of one target at its prescription dose.
#[derive(Clone, Debug)]
pub(super) struct Conformity {
    /// Prescription dose D_Rx (Gy).
    pub(super) rx_gy: f32,
    /// Target volume, as sampled inside the dose grid (mm³).
    pub(super) tv_mm3: f32,
    /// Part of the target at or above D_Rx (mm³).
    pub(super) tv_piv_mm3: f32,
    /// Share of the target's closed-surface volume that lies inside the grid.
    pub(super) tv_in_grid: f32,
    /// Prescription isodose, localised to the target.
    pub(super) piv: IsodoseVolume,
    /// Half-prescription isodose, localised to the target.
    pub(super) piv50: IsodoseVolume,
    /// Whether an External structure restricted the isodose volumes.
    pub(super) body_restricted: bool,
}

/// Why a metric has no value.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum MetricIssue {
    /// Part of the target lies outside the dose grid.
    TargetOutsideGrid,
    /// No part of the target reaches the isodose level.
    NoCoverage,
    /// The isodose at `level_gy` continues past the edge of the dose grid.
    ReachesGridEdge { level_gy: f32 },
    /// The isodose at `level_gy` has merged with that of other separate
    /// targets (structure indices).
    MergedWith { level_gy: f32, targets: Vec<usize> },
}

impl Conformity {
    /// TV_PIV / TV.
    pub(super) fn coverage(&self) -> Option<f32> {
        (self.tv_mm3 > 0.0).then(|| self.tv_piv_mm3 / self.tv_mm3)
    }

    /// TV_PIV / PIV — the share of the isodose that lies in the target.
    pub(super) fn selectivity(&self) -> Option<f32> {
        (self.piv.local_mm3 > 0.0).then(|| self.tv_piv_mm3 / self.piv.local_mm3)
    }

    /// What prevents a meaningful CI (RTOG and Paddick share it).
    pub(super) fn ci_issue(&self) -> Option<MetricIssue> {
        if self.tv_in_grid < MIN_TV_IN_GRID {
            return Some(MetricIssue::TargetOutsideGrid);
        }
        Self::isodose_issue(&self.piv)
    }

    /// What prevents a meaningful GI — both isodoses enter it.
    pub(super) fn gi_issue(&self) -> Option<MetricIssue> {
        self.ci_issue().or_else(|| Self::isodose_issue(&self.piv50))
    }

    fn isodose_issue(iso: &IsodoseVolume) -> Option<MetricIssue> {
        if iso.local_mm3 <= 0.0 {
            Some(MetricIssue::NoCoverage)
        } else if !iso.merged_with.is_empty() {
            Some(MetricIssue::MergedWith {
                level_gy: iso.level_gy,
                targets: iso.merged_with.clone(),
            })
        } else if iso.reaches_grid_edge {
            Some(MetricIssue::ReachesGridEdge {
                level_gy: iso.level_gy,
            })
        } else {
            None
        }
    }

    /// PIV / TV.
    pub(super) fn ci_rtog(&self) -> Result<f32, MetricIssue> {
        match self.ci_issue() {
            Some(issue) => Err(issue),
            None => Ok(self.piv.local_mm3 / self.tv_mm3),
        }
    }

    /// TV_PIV² / (TV · PIV).
    pub(super) fn ci_paddick(&self) -> Result<f32, MetricIssue> {
        match self.ci_issue() {
            Some(issue) => Err(issue),
            None => Ok(self.tv_piv_mm3 * self.tv_piv_mm3 / (self.tv_mm3 * self.piv.local_mm3)),
        }
    }

    /// PIV₅₀ / PIV.
    pub(super) fn gi(&self) -> Result<f32, MetricIssue> {
        match self.gi_issue() {
            Some(issue) => Err(issue),
            None => Ok(self.piv50.local_mm3 / self.piv.local_mm3),
        }
    }
}

/// Grid dimensions `(nz, nr, nc)` and the linear index of `[k, j, i]`.
#[derive(Clone, Copy)]
struct Dims {
    nz: usize,
    nr: usize,
    nc: usize,
}

impl Dims {
    fn len(self) -> usize {
        self.nz * self.nr * self.nc
    }

    #[inline]
    fn idx(self, k: usize, j: usize, i: usize) -> usize {
        (k * self.nr + j) * self.nc + i
    }

    #[inline]
    fn kji(self, v: usize) -> (usize, usize, usize) {
        let i = v % self.nc;
        let j = (v / self.nc) % self.nr;
        (v / (self.nc * self.nr), j, i)
    }

    fn on_boundary(self, v: usize) -> bool {
        let (k, j, i) = self.kji(v);
        k == 0 || j == 0 || i == 0 || k + 1 == self.nz || j + 1 == self.nr || i + 1 == self.nc
    }
}

/// Sub-sample counts of one voxel of the target's index box.
#[derive(Clone, Copy, Default)]
struct BoxVoxel {
    /// Sub-samples inside the target.
    inside: u32,
    /// … of which at or above D_Rx / D_Rx/2.
    inside_ge: [u32; 2],
    /// Sub-samples outside the target at or above D_Rx / D_Rx/2.
    outside_ge: [u32; 2],
}

/// Compute the conformity metrics of `target` at the prescription `rx_gy`.
///
/// `others` are the other prescription targets (structure index, mesh), used
/// only to recognise merged isodoses; `body` restricts the isodose volumes.
/// Meshes are in the MPR frame, `mesh_frame_origin` is its patient-space
/// origin (see `dvh::compute_dvh`). `None` when the target misses the grid.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_conformity(
    target: &StructureMesh,
    rx_gy: f32,
    others: &[(usize, &StructureMesh)],
    body: Option<&StructureMesh>,
    dose: &ImageVolume,
    dose_iop: [f32; 6],
    mesh_frame_origin: [f32; 3],
    mode: DoseInterpolation,
) -> Option<Conformity> {
    // Derived quantity: sample an uneven dose grid through a uniform
    // resampling of it (plan-76 §3.5).
    let resampled = dose.uniform_resampled();
    let dose = resampled.as_ref().unwrap_or(dose);
    let spacing = dose.geometry.uniform_spacing()?;
    let dims = Dims {
        nz: dose.n_slices(),
        nr: dose.rows(),
        nc: dose.cols(),
    };
    if dims.len() == 0 || !rx_gy.is_finite() || rx_gy <= 0.0 {
        return None;
    }
    let frame = DoseFrame::new(dose, dose_iop, mesh_frame_origin)?;
    let tbox = mesh_index_box(target, dose, &frame)?;
    let levels = [rx_gy, 0.5 * rx_gy];

    let (dz, dy, dx) = spacing;
    let voxel_mm3 = (dz * dy * dx).abs();
    let f = choose_subdivision(
        target.voxel_mm3,
        spacing,
        tbox.voxels(),
        &DvhParams::default(),
    );
    let sub_mm3 = voxel_mm3 / (f[0] * f[1] * f[2]) as f32;
    let lattice = SubLattice::new(f, dims, mode);

    // ── Target box: every voxel subdivided, inside/outside the target ────────
    let box_voxels = sample_target_box(target, dose, &frame, &tbox, dims, &lattice, levels);
    let tv_samples: u64 = box_voxels.iter().map(|(_, b)| b.inside as u64).sum();
    let tv_mm3 = tv_samples as f32 * sub_mm3;
    let tv_piv_mm3 = box_voxels
        .iter()
        .map(|(_, b)| b.inside_ge[0] as u64)
        .sum::<u64>() as f32
        * sub_mm3;
    let tv_in_grid = if target.voxel_mm3 > 0.0 {
        (tv_mm3 / target.voxel_mm3).min(1.0)
    } else {
        0.0
    };

    let body_mask = body.map(|b| inside_mask(b, &frame, dims, None));
    let (nmin, nmax) = neighbourhood_range(dose, dims);

    // ── Other targets: the separate ones label their voxels ──────────────────
    let footprint: Vec<usize> = box_voxels
        .iter()
        .filter(|(_, b)| b.inside > 0)
        .map(|&(v, _)| v)
        .collect();
    let owner = separate_target_owners(others, dose, &frame, dims, &footprint);

    let mut isodose = levels.iter().enumerate().map(|(li, &level)| {
        let frac = isodose_fractions(
            dose,
            dims,
            &lattice,
            level,
            voxel_mm3,
            sub_mm3,
            (&nmin, &nmax),
            body_mask.as_deref(),
            &box_voxels,
            li,
        );
        let seeds = box_voxels
            .iter()
            .filter(|(_, b)| b.inside_ge[li] > 0)
            .map(|&(v, _)| v);
        localise(&frac, dims, seeds, owner.as_ref(), level)
    });
    let piv = isodose.next()?;
    let piv50 = isodose.next()?;

    Some(Conformity {
        rx_gy,
        tv_mm3,
        tv_piv_mm3,
        tv_in_grid,
        piv,
        piv50,
        body_restricted: body_mask.is_some(),
    })
}

/// The per-axis sub-sample offsets of one voxel, in index units relative to
/// the voxel centre — the lattice of `dvh::compute_dvh_with_params`.
struct SubLattice {
    offsets: [Vec<f32>; 3],
    max: [f32; 3],
    mode: DoseInterpolation,
}

impl SubLattice {
    fn new(f: [u32; 3], dims: Dims, mode: DoseInterpolation) -> Self {
        let axis = |n: u32| -> Vec<f32> {
            let inv = 1.0 / n as f32;
            (0..n).map(|s| -0.5 + (s as f32 + 0.5) * inv).collect()
        };
        Self {
            offsets: [axis(f[0]), axis(f[1]), axis(f[2])],
            max: [
                (dims.nc - 1) as f32,
                (dims.nr - 1) as f32,
                (dims.nz - 1) as f32,
            ],
            mode,
        }
    }

    /// Visit every sub-sample of voxel `[k, j, i]` with its unclamped index
    /// position `(cf, rf, zf)` and its dose. Dose is read at the position
    /// clamped into the voxel-centre hull, as the DVH does: the sampler returns
    /// 0 outside, which would bias the half-voxel skirt of the grid low.
    fn for_each(
        &self,
        dose: &ImageVolume,
        k: usize,
        j: usize,
        i: usize,
        mut visit: impl FnMut(f32, f32, f32, f32),
    ) {
        for &oz in &self.offsets[2] {
            let zf = k as f32 + oz;
            let zc = zf.clamp(0.0, self.max[2]);
            for &oy in &self.offsets[1] {
                let rf = j as f32 + oy;
                let rc = rf.clamp(0.0, self.max[1]);
                for &ox in &self.offsets[0] {
                    let cf = i as f32 + ox;
                    let d = dose_sample(dose, self.mode, zc, rc, cf.clamp(0.0, self.max[0]));
                    let d = if d.is_finite() { d } else { 0.0 };
                    visit(cf, rf, zf, d);
                }
            }
        }
    }
}

/// Subdivide every voxel of the target's index box and count its sub-samples
/// inside the target and at or above each level. Returns `(linear index,
/// counts)` for every box voxel, in grid order.
fn sample_target_box(
    target: &StructureMesh,
    dose: &ImageVolume,
    frame: &DoseFrame,
    tbox: &IndexBox,
    dims: Dims,
    lattice: &SubLattice,
    levels: [f32; 2],
) -> Vec<(usize, BoxVoxel)> {
    (tbox.k0..=tbox.k1)
        .into_par_iter()
        .flat_map_iter(|k| {
            let mut out = Vec::new();
            for j in tbox.j0..=tbox.j1 {
                for i in tbox.i0..=tbox.i1 {
                    let mut b = BoxVoxel::default();
                    lattice.for_each(dose, k, j, i, |cf, rf, zf, d| {
                        let inside = point_in_mesh(target, frame.index_to_world(cf, rf, zf));
                        if inside {
                            b.inside += 1;
                        }
                        for (li, &level) in levels.iter().enumerate() {
                            if d >= level {
                                if inside {
                                    b.inside_ge[li] += 1;
                                } else {
                                    b.outside_ge[li] += 1;
                                }
                            }
                        }
                    });
                    out.push((dims.idx(k, j, i), b));
                }
            }
            out
        })
        .collect()
}

/// Minimum and maximum dose over each voxel's 3×3×3 neighbourhood (clamped at
/// the grid faces) — bounds of every trilinear value inside the voxel.
/// Non-finite dose counts as 0, as the sampler's callers treat it.
fn neighbourhood_range(dose: &ImageVolume, dims: Dims) -> (Vec<f32>, Vec<f32>) {
    let Dims { nz, nr, nc } = dims;
    let plane = nr * nc;
    let mut base = vec![0.0_f32; dims.len()];
    base.par_chunks_mut(plane).enumerate().for_each(|(k, out)| {
        let slice = dose.axial_slice(k);
        for j in 0..nr {
            for i in 0..nc {
                let v = slice[[j, i]];
                out[j * nc + i] = if v.is_finite() { v } else { 0.0 };
            }
        }
    });

    let pass = |src: &[f32], op: fn(f32, f32) -> f32| -> Vec<f32> {
        // Along i, then j, within each slice.
        let mut a = vec![0.0_f32; src.len()];
        a.par_chunks_mut(plane).enumerate().for_each(|(k, out)| {
            let s = &src[k * plane..(k + 1) * plane];
            for j in 0..nr {
                for i in 0..nc {
                    let r = j * nc;
                    let mut m = s[r + i];
                    if i > 0 {
                        m = op(m, s[r + i - 1]);
                    }
                    if i + 1 < nc {
                        m = op(m, s[r + i + 1]);
                    }
                    out[r + i] = m;
                }
            }
        });
        let mut b = vec![0.0_f32; src.len()];
        b.par_chunks_mut(plane).enumerate().for_each(|(k, out)| {
            let s = &a[k * plane..(k + 1) * plane];
            for j in 0..nr {
                for i in 0..nc {
                    let mut m = s[j * nc + i];
                    if j > 0 {
                        m = op(m, s[(j - 1) * nc + i]);
                    }
                    if j + 1 < nr {
                        m = op(m, s[(j + 1) * nc + i]);
                    }
                    out[j * nc + i] = m;
                }
            }
        });
        // Along k.
        a.par_chunks_mut(plane).enumerate().for_each(|(k, out)| {
            for p in 0..plane {
                let mut m = b[k * plane + p];
                if k > 0 {
                    m = op(m, b[(k - 1) * plane + p]);
                }
                if k + 1 < nz {
                    m = op(m, b[(k + 1) * plane + p]);
                }
                out[p] = m;
            }
        });
        a
    };
    (pass(&base, f32::min), pass(&base, f32::max))
}

/// Isodose volume per voxel (mm³) at `level`: the part of each voxel whose
/// sub-samples are at or above it, restricted to the body, with the target
/// box taken from its full subdivision (`box_voxels`, level index `li`).
#[allow(clippy::too_many_arguments)]
fn isodose_fractions(
    dose: &ImageVolume,
    dims: Dims,
    lattice: &SubLattice,
    level: f32,
    voxel_mm3: f32,
    sub_mm3: f32,
    (nmin, nmax): (&[f32], &[f32]),
    body: Option<&[bool]>,
    box_voxels: &[(usize, BoxVoxel)],
    li: usize,
) -> Vec<f32> {
    let plane = dims.nr * dims.nc;
    let mut frac = vec![0.0_f32; dims.len()];
    frac.par_chunks_mut(plane).enumerate().for_each(|(k, out)| {
        for j in 0..dims.nr {
            for i in 0..dims.nc {
                let v = dims.idx(k, j, i);
                if nmax[v] < level || body.is_some_and(|b| !b[v]) {
                    continue;
                }
                out[v - k * plane] = if nmin[v] >= level {
                    voxel_mm3
                } else {
                    let mut n = 0_u32;
                    lattice.for_each(dose, k, j, i, |_, _, _, d| {
                        if d >= level {
                            n += 1;
                        }
                    });
                    n as f32 * sub_mm3
                };
            }
        }
    });
    // The target box was subdivided in full: its own counts replace the above.
    // Target samples count even outside the body (a PTV reaching into the
    // build-up region), the rest only inside it.
    for &(v, b) in box_voxels {
        let outside = if body.is_none_or(|m| m[v]) {
            b.outside_ge[li]
        } else {
            0
        };
        frac[v] = (b.inside_ge[li] + outside) as f32 * sub_mm3;
    }
    frac
}

/// Voxels whose centre lies inside `mesh`, over the whole grid, or over
/// `limit` when given. One ray per grid row, cast along the column axis from
/// outside the mesh: a centre is inside when an odd number of surface
/// crossings precede it. A row whose crossings do not pair up (a ray that
/// grazed the surface) falls back to one `point_in_mesh` per voxel.
fn inside_mask(
    mesh: &StructureMesh,
    frame: &DoseFrame,
    dims: Dims,
    limit: Option<&IndexBox>,
) -> Vec<bool> {
    let full = IndexBox {
        i0: 0,
        i1: dims.nc - 1,
        j0: 0,
        j1: dims.nr - 1,
        k0: 0,
        k1: dims.nz - 1,
    };
    let b = limit.unwrap_or(&full);
    let (lo, hi) = mesh.aabb();
    let diag = ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt();
    let grid_span = dims.nc as f32 * frame.dx.abs();
    // Far enough back that the ray starts outside the mesh.
    let back = diag + grid_span + 10.0;
    let step = frame.dx.abs();
    let a = frame.index_to_world(0.0, 0.0, 0.0);
    let c = frame.index_to_world(1.0, 0.0, 0.0);
    let dir = normalize3([c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
    // Rays run off the voxel-centre lattice by a small, incommensurate offset,
    // so they do not systematically meet grid-aligned mesh edges (see
    // `point_in_mesh`). A hundredth of a voxel is immaterial for the mask.
    const JITTER_ROW: f32 = 0.0137;
    const JITTER_SLICE: f32 = 0.0071;

    let mut mask = vec![false; dims.len()];
    mask.par_chunks_mut(dims.nc)
        .enumerate()
        .for_each(|(row, out)| {
            let k = row / dims.nr;
            let j = row % dims.nr;
            if k < b.k0 || k > b.k1 || j < b.j0 || j > b.j1 {
                return;
            }
            let p0 =
                frame.index_to_world(b.i0 as f32, j as f32 + JITTER_ROW, k as f32 + JITTER_SLICE);
            let origin = [
                p0[0] - dir[0] * back,
                p0[1] - dir[1] * back,
                p0[2] - dir[2] * back,
            ];
            let hits = ray_mesh_crossings(mesh, origin, dir, 1e-3);
            let row = out[b.i0..=b.i1].iter_mut().enumerate();
            if hits.len() % 2 == 1 {
                for (n, inside) in row {
                    let i = (b.i0 + n) as f32;
                    *inside = point_in_mesh(mesh, frame.index_to_world(i, j as f32, k as f32));
                }
                return;
            }
            let mut h = 0;
            for (n, inside) in row {
                let t = back + n as f32 * step;
                while h < hits.len() && hits[h] < t {
                    h += 1;
                }
                *inside = h % 2 == 1;
            }
        });
    mask
}

/// Label the voxels of every *separate* other target with its position in
/// `others` + 1 (0 = none). `None` when no other target is separate.
///
/// Two targets are separate unless one mostly lies within the other: nested
/// volumes (a boost inside its elective PTV) share their isodoses by design.
fn separate_target_owners(
    others: &[(usize, &StructureMesh)],
    dose: &ImageVolume,
    frame: &DoseFrame,
    dims: Dims,
    footprint: &[usize],
) -> Option<(Vec<u16>, Vec<usize>)> {
    if others.is_empty() {
        return None;
    }
    let mut owner = vec![0_u16; dims.len()];
    let mut ids: Vec<usize> = Vec::new();
    for &(si, mesh) in others {
        let Some(obox) = mesh_index_box(mesh, dose, frame) else {
            continue;
        };
        let mask = inside_mask(mesh, frame, dims, Some(&obox));
        let mut voxels: Vec<usize> = mask
            .iter()
            .enumerate()
            .filter_map(|(v, &inside)| inside.then_some(v))
            .collect();
        if voxels.is_empty() {
            // Smaller than a voxel: the voxel holding its box centre stands in.
            let v = dims.idx(
                (obox.k0 + obox.k1) / 2,
                (obox.j0 + obox.j1) / 2,
                (obox.i0 + obox.i1) / 2,
            );
            voxels.push(v);
        }
        // `footprint` is in grid order (it comes from a grid-order box scan).
        let shared = voxels
            .iter()
            .filter(|v| footprint.binary_search(v).is_ok())
            .count();
        let smaller = voxels.len().min(footprint.len()).max(1);
        if shared * 2 >= smaller {
            continue; // nested, not separate
        }
        ids.push(si);
        let label = ids.len() as u16;
        for v in voxels {
            if owner[v] == 0 {
                owner[v] = label;
            }
        }
    }
    (!ids.is_empty()).then_some((owner, ids))
}

/// Grow the isodose components (voxels with a non-zero fraction, 26-connected)
/// that contain a seed voxel, and measure them.
fn localise(
    frac: &[f32],
    dims: Dims,
    seeds: impl Iterator<Item = usize>,
    owner: Option<&(Vec<u16>, Vec<usize>)>,
    level_gy: f32,
) -> IsodoseVolume {
    let total_mm3 = frac.par_iter().map(|&v| v as f64).sum::<f64>() as f32;
    let mut visited = vec![false; frac.len()];
    let mut queue: VecDeque<usize> = VecDeque::new();
    for s in seeds {
        if frac[s] > 0.0 && !visited[s] {
            visited[s] = true;
            queue.push_back(s);
        }
    }

    let mut local = 0.0_f64;
    let mut edge = false;
    let mut merged: Vec<usize> = Vec::new();
    while let Some(v) = queue.pop_front() {
        local += frac[v] as f64;
        edge |= dims.on_boundary(v);
        if let Some((labels, ids)) = owner {
            let l = labels[v];
            if l > 0 {
                let si = ids[l as usize - 1];
                if !merged.contains(&si) {
                    merged.push(si);
                }
            }
        }
        let (k, j, i) = dims.kji(v);
        for nk in k.saturating_sub(1)..=(k + 1).min(dims.nz - 1) {
            for nj in j.saturating_sub(1)..=(j + 1).min(dims.nr - 1) {
                for ni in i.saturating_sub(1)..=(i + 1).min(dims.nc - 1) {
                    let n = dims.idx(nk, nj, ni);
                    if !visited[n] && frac[n] > 0.0 {
                        visited[n] = true;
                        queue.push_back(n);
                    }
                }
            }
        }
    }
    merged.sort_unstable();

    IsodoseVolume {
        level_gy,
        local_mm3: local as f32,
        total_mm3,
        reaches_grid_edge: edge,
        merged_with: merged,
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::mpr_viewer::structure_mesh::synthetic_sphere_mesh;
    use ndarray::Array3;

    const IDENTITY_IOP: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// Dose grid at the origin with 1 mm voxels and identity IOP, holding
    /// `f(p)` sampled at each voxel centre `p` (mm).
    fn dose_grid(n: usize, f: impl Fn([f32; 3]) -> f32) -> ImageVolume {
        let mut data = Array3::<f32>::zeros((n, n, n));
        for k in 0..n {
            for j in 0..n {
                for i in 0..n {
                    data[[k, j, i]] = f([i as f32, j as f32, k as f32]);
                }
            }
        }
        ImageVolume::uniform(
            data,
            (1.0, 1.0, 1.0),
            [0.0; 3],
            Some(IDENTITY_IOP),
            Some("RTDOSE".to_string()),
        )
    }

    fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    /// Radially falling dose, 1 at `c` and 0 at radius `r0` and beyond.
    fn cone(c: [f32; 3], r0: f32) -> impl Fn([f32; 3]) -> f32 {
        move |p| (1.0 - dist(p, c) / r0).max(0.0) * 40.0
    }

    fn sphere(c: [f32; 3], r: f32) -> StructureMesh {
        synthetic_sphere_mesh(c, r, (1.0, 1.0, 1.0), 48, 64)
    }

    fn ball_mm3(r: f32) -> f32 {
        4.0 / 3.0 * std::f32::consts::PI * r.powi(3)
    }

    /// A binary dose — 1 Gy in every voxel whose centre lies in the target —
    /// means boxes of constant dose. Nearest measures it as such; trilinear
    /// reads it as a smooth dose and erodes the 1 Gy isodose by half a voxel.
    #[test]
    fn nearest_measures_a_binary_dose_as_voxel_boxes() {
        let (c, r) = ([12.0, 12.0, 12.0], 6.0);
        let dose = dose_grid(25, |p| if dist(p, c) <= r { 1.0 } else { 0.0 });
        let target = sphere(c, r);
        let coverage = |mode| {
            compute_conformity(&target, 1.0, &[], None, &dose, IDENTITY_IOP, [0.0; 3], mode)
                .and_then(|m| m.coverage())
                .expect("coverage")
        };
        let nearest = coverage(DoseInterpolation::Nearest);
        let linear = coverage(DoseInterpolation::Linear);
        assert!(nearest > 0.9, "nearest coverage {nearest}");
        assert!(
            linear < nearest - 0.1,
            "linear {linear} vs nearest {nearest}"
        );
    }

    /// A dose cone whose prescription isodose is exactly the target sphere:
    /// full coverage, no spill, so both CIs are ≈ 1. Its half-prescription
    /// isodose is the sphere of radius (r0 + r)/2, which fixes GI.
    #[test]
    fn a_perfectly_conformal_isodose_scores_one() {
        let c = [20.0, 20.0, 20.0];
        let (r, r0) = (6.0, 18.0);
        let dose = dose_grid(41, cone(c, r0));
        // D_Rx at the target surface: 40 · (1 − r/r0).
        let rx = 40.0 * (1.0 - r / r0);
        let m = compute_conformity(
            &sphere(c, r),
            rx,
            &[],
            None,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");

        let cov = m.coverage().unwrap();
        assert!(cov > 0.98, "coverage {cov}");
        let rtog = m.ci_rtog().unwrap();
        assert!((rtog - 1.0).abs() < 0.03, "CI_RTOG {rtog}");
        let paddick = m.ci_paddick().unwrap();
        assert!(paddick > 0.97 && paddick <= 1.0, "Paddick {paddick}");

        // Half the level sits at radius r50 with 1 − r50/r0 = (1 − r/r0)/2.
        let r50 = r0 - (r0 - r) / 2.0;
        let gi = m.gi().unwrap();
        let expected = ball_mm3(r50) / ball_mm3(r);
        assert!(
            (gi / expected - 1.0).abs() < 0.03,
            "GI {gi}, expected {expected}"
        );
    }

    /// An isodose shifted off the target keeps its size (CI_RTOG ≈ 1) but
    /// loses overlap — exactly what Paddick's CI is there to catch.
    #[test]
    fn a_shifted_isodose_fools_rtog_but_not_paddick() {
        let (r, r0) = (6.0, 18.0);
        let dose = dose_grid(41, cone([23.0, 20.0, 20.0], r0));
        let rx = 40.0 * (1.0 - r / r0);
        let m = compute_conformity(
            &sphere([20.0, 20.0, 20.0], r),
            rx,
            &[],
            None,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");
        let rtog = m.ci_rtog().unwrap();
        let paddick = m.ci_paddick().unwrap();
        assert!((rtog - 1.0).abs() < 0.08, "CI_RTOG {rtog}");
        assert!(paddick < 0.6, "Paddick {paddick}");
        assert!(m.tv_piv_mm3 <= m.piv.local_mm3 && m.tv_piv_mm3 <= m.tv_mm3);
    }

    /// Two lesions with their own isodose islands: each target's PIV is its
    /// own island only; the other island is neither spill nor merged.
    #[test]
    fn a_separate_lesion_isodose_is_not_counted_as_spill() {
        let (a, b) = ([12.0, 20.0, 20.0], [30.0, 20.0, 20.0]);
        let (r, r0) = (4.0, 8.0);
        let dose = dose_grid(41, |p| cone(a, r0)(p).max(cone(b, r0)(p)));
        let rx = 40.0 * (1.0 - r / r0);
        let (ta, tb) = (sphere(a, r), sphere(b, r));
        let m = compute_conformity(
            &ta,
            rx,
            &[(7, &tb)],
            None,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");
        assert!(m.piv.merged_with.is_empty());
        assert!(
            m.piv.local_mm3 < 0.6 * m.piv.total_mm3,
            "local {} of total {}",
            m.piv.local_mm3,
            m.piv.total_mm3
        );
        // TV is now resolved to well under 1 %; the remaining ~4 % is the
        // prescription isodose: the cone is concave, so trilinear sampling on a
        // 1 mm grid underestimates it between voxel centres and pulls the
        // isodose slightly inwards.
        assert!((m.ci_rtog().unwrap() - 1.0).abs() < 0.05);
    }

    /// Lesions close enough that the half-prescription isodoses join: CI is
    /// still attributable, GI is not.
    #[test]
    fn a_merged_half_isodose_withholds_gi_only() {
        let (a, b) = ([14.0, 20.0, 20.0], [26.0, 20.0, 20.0]);
        // Prescription islands of radius 3, half-prescription spheres of
        // radius 6.5 around centres 12 mm apart: the latter overlap.
        let (r, r0) = (3.0, 10.0);
        let dose = dose_grid(41, |p| cone(a, r0)(p).max(cone(b, r0)(p)));
        let rx = 40.0 * (1.0 - r / r0);
        let (ta, tb) = (sphere(a, r), sphere(b, r));
        let m = compute_conformity(
            &ta,
            rx,
            &[(7, &tb)],
            None,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");
        assert!(m.ci_paddick().is_ok());
        assert_eq!(
            m.gi(),
            Err(MetricIssue::MergedWith {
                level_gy: 0.5 * rx,
                targets: vec![7]
            })
        );
    }

    /// A boost nested inside its elective target is not a separate lesion:
    /// the elective target's isodose may cover it without being "merged".
    #[test]
    fn a_nested_boost_is_not_a_merge() {
        let c = [20.0, 20.0, 20.0];
        let dose = dose_grid(41, cone(c, 18.0));
        let (outer, boost) = (sphere(c, 8.0), sphere(c, 3.0));
        let m = compute_conformity(
            &outer,
            20.0,
            &[(3, &boost)],
            None,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");
        assert!(m.piv.merged_with.is_empty() && m.piv50.merged_with.is_empty());
        let m = compute_conformity(
            &boost,
            30.0,
            &[(1, &outer)],
            None,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");
        assert!(m.piv.merged_with.is_empty() && m.piv50.merged_with.is_empty());
    }

    /// Dose outside the body mesh does not count; the uniform field fills the
    /// whole grid, so without the body PIV would be the whole grid.
    #[test]
    fn the_body_restricts_the_isodose_volume() {
        let c = [20.0, 20.0, 20.0];
        let dose = dose_grid(41, |_| 10.0);
        let (target, body) = (sphere(c, 4.0), sphere(c, 12.0));
        let m = compute_conformity(
            &target,
            5.0,
            &[],
            Some(&body),
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");
        assert!(m.body_restricted);
        let expected = ball_mm3(12.0);
        assert!(
            (m.piv.local_mm3 / expected - 1.0).abs() < 0.03,
            "PIV {} vs body {expected}",
            m.piv.local_mm3
        );
        // The same field unrestricted fills the grid and touches its edge.
        let m = compute_conformity(
            &target,
            5.0,
            &[],
            None,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");
        assert_eq!(
            m.ci_rtog(),
            Err(MetricIssue::ReachesGridEdge { level_gy: 5.0 })
        );
    }

    /// Dose below the prescription everywhere: nothing to measure.
    #[test]
    fn no_coverage_is_reported_not_divided_by() {
        let c = [20.0, 20.0, 20.0];
        let dose = dose_grid(41, |_| 1.0);
        let m = compute_conformity(
            &sphere(c, 4.0),
            60.0,
            &[],
            None,
            &dose,
            IDENTITY_IOP,
            [0.0; 3],
            DoseInterpolation::Linear,
        )
        .expect("metrics");
        assert_eq!(m.coverage(), Some(0.0));
        assert_eq!(m.ci_paddick(), Err(MetricIssue::NoCoverage));
    }
}
