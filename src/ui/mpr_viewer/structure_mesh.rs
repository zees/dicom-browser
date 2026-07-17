// ---------------------------------------------------------------------------
// Smoothed structure reconstruction: build a 3D signed distance field from RT
// structure contours, extract a triangle mesh via marching tetrahedra, and
// slice the mesh against arbitrary planes to draw MPR / BEV overlays.
//
// The mesh-based pipeline replaces the previous binary voxel occupancy mask,
// removing the stair-step appearance of contours in coronal / sagittal views.
// ---------------------------------------------------------------------------

use log::warn;
use rayon::prelude::*;

use crate::model::SegMask;

use super::geometry::{cross3, dot3};
#[cfg(test)]
use super::types::Plane;
use super::types::ResolvedContourSampling;

// ── Public types ─────────────────────────────────────────────────────────────

#[derive(Clone)]
pub(super) struct StructureMesh {
    pub(super) vertices: Vec<[f32; 3]>,
    pub(super) triangles: Vec<[u32; 3]>,
    pub(super) aabb_min: [f32; 3],
    pub(super) aabb_max: [f32; 3],
    pub(super) bvh: TriangleBvh,
    /// Closed-surface volume in mm³ (signed-tetrahedron sum).
    pub(super) voxel_mm3: f32,
}

#[derive(Clone)]
pub(super) struct TriangleBvh {
    nodes: Vec<BvhNode>,
    /// Triangle indices into `StructureMesh::triangles`, grouped per leaf node.
    tri_indices: Vec<u32>,
}

#[derive(Clone, Copy)]
struct BvhNode {
    aabb_min: [f32; 3],
    aabb_max: [f32; 3],
    /// Internal: `left`/`right` are child node indices (≥ 0).
    /// Leaf: `left = !start`, `right = !end` — both negative, range
    /// `[start, end)` in `TriangleBvh::tri_indices`.
    left: i32,
    right: i32,
}

pub(super) struct SignedDistanceField {
    pub(super) origin: [f32; 3],
    pub(super) spacing: [f32; 3],
    pub(super) dims: [usize; 3],
    pub(super) data: Vec<f32>,
}

// ── Orchestrator ─────────────────────────────────────────────────────────────

/// Build a smoothed triangle mesh for one RT structure.
///
/// `ct_spacing` is `(dz, dy, dx)` — the SDF grid uses the in-plane spacings
/// directly and oversamples along z to recover sub-slice smoothness.
pub(super) fn build_structure_mesh(
    resolved: &[ResolvedContourSampling],
    ct_spacing: (f32, f32, f32),
) -> Option<StructureMesh> {
    let sdf = build_sdf(resolved, ct_spacing)?;
    mesh_from_sdf(sdf)
}

/// Build a smoothed triangle mesh for one DICOM Segmentation segment from its
/// binary voxel occupancy grid.
pub(super) fn build_structure_mesh_from_mask(mask: &SegMask) -> Option<StructureMesh> {
    let sdf = build_sdf_from_mask(mask)?;
    mesh_from_sdf(sdf)
}

/// Shared tail of the mesh pipeline: iso-surface extraction, AABB, BVH, volume.
fn mesh_from_sdf(sdf: SignedDistanceField) -> Option<StructureMesh> {
    let (vertices, triangles) = marching_tetrahedra(&sdf);
    if triangles.is_empty() {
        return None;
    }

    let (aabb_min, aabb_max) = compute_aabb(&vertices);
    let bvh = build_bvh(&vertices, &triangles);
    let voxel_mm3 = mesh_volume_mm3(&vertices, &triangles);

    Some(StructureMesh {
        vertices,
        triangles,
        aabb_min,
        aabb_max,
        bvh,
        voxel_mm3,
    })
}

// ── SDF construction ─────────────────────────────────────────────────────────

const MAX_SDF_VOXELS: usize = 5_000_000;

/// Build an axis-aligned signed-distance field that brackets all contours.
fn build_sdf(
    resolved: &[ResolvedContourSampling],
    ct_spacing: (f32, f32, f32),
) -> Option<SignedDistanceField> {
    build_sdf_with_budget(resolved, ct_spacing, MAX_SDF_VOXELS)
}

/// `build_sdf` with an explicit voxel budget so tests can exercise the
/// grid-coarsening path without allocating multi-million-voxel grids.
fn build_sdf_with_budget(
    resolved: &[ResolvedContourSampling],
    ct_spacing: (f32, f32, f32),
    max_voxels: usize,
) -> Option<SignedDistanceField> {
    if resolved.is_empty() {
        return None;
    }

    let (dz, dy, dx) = ct_spacing;
    if dz <= 0.0 || dy <= 0.0 || dx <= 0.0 {
        return None;
    }

    // ── 1. Bounding box (patient mm) across all contour points ──────────────
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for r in resolved {
        for p in &r.points_mm {
            for i in 0..3 {
                if p[i] < min[i] {
                    min[i] = p[i];
                }
                if p[i] > max[i] {
                    max[i] = p[i];
                }
            }
        }
    }
    if !min.iter().chain(max.iter()).all(|v| v.is_finite()) {
        return None;
    }

    // ── 2. Resolution & margin ──────────────────────────────────────────────
    let margin = 2.0 * dx.max(dy).max(dz);
    let lo = [min[0] - margin, min[1] - margin, min[2] - margin];
    let hi = [max[0] + margin, max[1] + margin, max[2] + margin];

    // Half-z spacing recovers sub-slice detail; in-plane spacing unchanged.
    let mut spacing = [dx, dy, dz * 0.5];

    let dims_for = |sp: [f32; 3]| -> [usize; 3] {
        [
            ((hi[0] - lo[0]) / sp[0]).ceil().max(2.0) as usize + 1,
            ((hi[1] - lo[1]) / sp[1]).ceil().max(2.0) as usize + 1,
            ((hi[2] - lo[2]) / sp[2]).ceil().max(2.0) as usize + 1,
        ]
    };

    let voxel_count = |d: [usize; 3]| -> usize { d[0].saturating_mul(d[1]).saturating_mul(d[2]) };
    let mut dims = dims_for(spacing);
    // First fallback: give up the half-z oversampling.
    if voxel_count(dims) > max_voxels {
        spacing = [dx, dy, dz];
        dims = dims_for(spacing);
    }
    // Still over budget (large ROIs like BODY / External): coarsen the grid
    // isotropically until it fits. A lower-resolution — but closed and
    // correctly placed — mesh beats dropping the mesh entirely and leaving
    // the overlay on the per-contour fallback (which draws as disconnected
    // "layers" in coronal / sagittal) forever.
    if voxel_count(dims) > max_voxels {
        let requested = voxel_count(dims);
        for _ in 0..16 {
            if voxel_count(dims) <= max_voxels {
                break;
            }
            let factor = ((voxel_count(dims) as f64 / max_voxels as f64).cbrt() as f32).max(1.05);
            spacing = [
                spacing[0] * factor,
                spacing[1] * factor,
                spacing[2] * factor,
            ];
            dims = dims_for(spacing);
        }
        if voxel_count(dims) > max_voxels {
            return None;
        }
        warn!(
            "structure mesh: SDF grid needs {requested} voxels (budget {max_voxels}) — coarsened to \
             spacing ({:.2},{:.2},{:.2}) mm, grid ({},{},{})",
            spacing[0], spacing[1], spacing[2], dims[0], dims[1], dims[2],
        );
    }

    let origin = lo;
    let nx = dims[0];
    let ny = dims[1];
    let nz = dims[2];

    // ── 3. Group contours by their z-plane (assumes axial RTSS contours) ────
    // Each (z_mm, list-of-polygons) tuple is one contour plane.
    let mut planes: Vec<(f32, Vec<&[[f32; 3]]>)> = Vec::new();
    for r in resolved {
        if r.points_mm.len() < 3 {
            continue;
        }
        let z_mm = r.points_mm[0][2];
        let mut inserted = false;
        for (existing_z, polys) in planes.iter_mut() {
            if (*existing_z - z_mm).abs() <= 0.25 * dz {
                polys.push(r.points_mm.as_slice());
                inserted = true;
                break;
            }
        }
        if !inserted {
            planes.push((z_mm, vec![r.points_mm.as_slice()]));
        }
    }
    if planes.is_empty() {
        return None;
    }
    planes.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    // ── 4. Build a 2D signed-distance slice at each contour plane ───────────
    let plane_slices: Vec<Vec<f32>> = planes
        .par_iter()
        .map(|(_, polys)| build_2d_sdf_slice(polys, origin, spacing, nx, ny))
        .collect();

    // ── 5. Stack the 2D slices into a 3D SDF, linearly interpolating in z ──
    let mut data = vec![0.0f32; nx * ny * nz];
    let cap_distance = margin * 0.5; // beyond this many mm past the end plane
    // the SDF tapers to clearly outside.
    data.par_chunks_mut(nx * ny)
        .enumerate()
        .for_each(|(k, slice)| {
            let z = origin[2] + k as f32 * spacing[2];
            fill_slice_from_stack(slice, z, &planes, &plane_slices, cap_distance);
        });

    // ── 6. Optional one-pass 3D box blur for in-plane smoothing ─────────────
    if spacing[0] > 1.0 || spacing[1] > 1.0 || spacing[2] > 1.0 {
        data = box_blur_3d(&data, dims);
    }

    Some(SignedDistanceField {
        origin,
        spacing,
        dims,
        data,
    })
}

/// Compute a 2D signed-distance slice for a single axial contour plane.
/// Result is stored row-major in `(nx, ny)`.
fn build_2d_sdf_slice(
    polys: &[&[[f32; 3]]],
    origin: [f32; 3],
    spacing: [f32; 3],
    nx: usize,
    ny: usize,
) -> Vec<f32> {
    let polys_xy: Vec<Vec<[f32; 2]>> = polys
        .iter()
        .map(|poly| poly.iter().map(|p| [p[0], p[1]]).collect())
        .collect();

    let mut slice = vec![f32::INFINITY; nx * ny];
    slice.par_chunks_mut(nx).enumerate().for_each(|(j, row)| {
        let y_mm = origin[1] + j as f32 * spacing[1];
        for (i, cell) in row.iter_mut().enumerate() {
            let x_mm = origin[0] + i as f32 * spacing[0];
            let mut best = f32::INFINITY;
            for poly in &polys_xy {
                let d = signed_distance_to_polygon(x_mm, y_mm, poly);
                if d < best {
                    best = d;
                }
            }
            *cell = best;
        }
    });
    slice
}

/// Signed distance from a point to a closed polygon in 2D.
/// Negative inside, positive outside; magnitude is the Euclidean distance to
/// the polygon boundary.
fn signed_distance_to_polygon(px: f32, py: f32, poly: &[[f32; 2]]) -> f32 {
    if poly.len() < 3 {
        return f32::INFINITY;
    }
    let mut min_d2 = f32::INFINITY;
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let [ax, ay] = poly[i];
        let [bx, by] = poly[j];

        // Even-odd ray test for inside.
        if (ay > py) != (by > py) {
            let denom = (by - ay).abs().max(1e-6);
            let x_int = (bx - ax) * (py - ay) / denom + ax;
            if px < x_int {
                inside = !inside;
            }
        }

        // Squared distance to segment (a, b).
        let dx = bx - ax;
        let dy = by - ay;
        let l2 = dx * dx + dy * dy;
        let t = if l2 > 1e-12 {
            (((px - ax) * dx + (py - ay) * dy) / l2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let qx = ax + t * dx;
        let qy = ay + t * dy;
        let dxp = px - qx;
        let dyp = py - qy;
        let d2 = dxp * dxp + dyp * dyp;
        if d2 < min_d2 {
            min_d2 = d2;
        }

        j = i;
    }
    let d = min_d2.sqrt();
    if inside { -d } else { d }
}

fn fill_slice_from_stack(
    out: &mut [f32],
    z_mm: f32,
    planes: &[(f32, Vec<&[[f32; 3]]>)],
    plane_slices: &[Vec<f32>],
    cap_distance: f32,
) {
    let n = planes.len();

    // Flat caps below the first and above the last contour plane: the SDF is
    // clamped to non-negative there so the iso-zero surface terminates at
    // exactly z = first/last contour z. (A dome cap would inflate the mesh
    // by the local 2D radius — wrong for clinical contour boundaries.)
    if n == 1 {
        let dz = (z_mm - planes[0].0).abs();
        for (o, s) in out.iter_mut().zip(plane_slices[0].iter()) {
            *o = (*s + dz).clamp(0.0, cap_distance);
        }
        return;
    }

    if z_mm <= planes[0].0 {
        let dz = planes[0].0 - z_mm;
        for (o, s) in out.iter_mut().zip(plane_slices[0].iter()) {
            *o = (*s + dz).clamp(0.0, cap_distance);
        }
        return;
    }
    if z_mm >= planes[n - 1].0 {
        let dz = z_mm - planes[n - 1].0;
        for (o, s) in out.iter_mut().zip(plane_slices[n - 1].iter()) {
            *o = (*s + dz).clamp(0.0, cap_distance);
        }
        return;
    }

    // Locate the interval [k, k+1] bracketing z_mm, then linearly interpolate
    // the two bracketing 2D SDFs.
    let mut k = 0;
    while k + 1 < n && planes[k + 1].0 < z_mm {
        k += 1;
    }
    let z_a = planes[k].0;
    let z_b = planes[k + 1].0;
    let t = ((z_mm - z_a) / (z_b - z_a)).clamp(0.0, 1.0);
    let slice_a = &plane_slices[k];
    let slice_b = &plane_slices[k + 1];
    for (idx, o) in out.iter_mut().enumerate() {
        let a = slice_a[idx];
        let b = slice_b[idx];
        *o = a * (1.0 - t) + b * t;
    }
}

fn box_blur_3d(input: &[f32], dims: [usize; 3]) -> Vec<f32> {
    let [nx, ny, nz] = dims;
    let mut out = vec![0.0f32; nx * ny * nz];
    let at = |i: isize, j: isize, k: isize| -> f32 {
        let ic = i.clamp(0, nx as isize - 1) as usize;
        let jc = j.clamp(0, ny as isize - 1) as usize;
        let kc = k.clamp(0, nz as isize - 1) as usize;
        input[kc * nx * ny + jc * nx + ic]
    };
    out.par_chunks_mut(nx * ny)
        .enumerate()
        .for_each(|(k, slice)| {
            let k_i = k as isize;
            for j in 0..ny {
                let j_i = j as isize;
                for i in 0..nx {
                    let i_i = i as isize;
                    let mut sum = 0.0f32;
                    for dk in -1..=1 {
                        for dj in -1..=1 {
                            for di in -1..=1 {
                                sum += at(i_i + di, j_i + dj, k_i + dk);
                            }
                        }
                    }
                    slice[j * nx + i] = sum * (1.0 / 27.0);
                }
            }
        });
    out
}

// ── SDF construction from a binary voxel mask ────────────────────────────────

/// Build a signed-distance field from a DICOM Segmentation binary occupancy
/// grid. Negative inside the segment, positive outside; the zero level sits on
/// the occupied/empty voxel boundary. Uses an exact anisotropic Euclidean
/// distance transform so coronal / sagittal reslices come out smooth rather
/// than stair-stepped.
fn build_sdf_from_mask(mask: &SegMask) -> Option<SignedDistanceField> {
    let (nz, ny, nx) = mask.dims;
    let (dz, dy, dx) = mask.spacing;
    if nx < 2 || ny < 2 || nz < 2 || dx <= 0.0 || dy <= 0.0 || dz <= 0.0 {
        return None;
    }
    let n = nx.saturating_mul(ny).saturating_mul(nz);
    if n == 0 {
        return None;
    }
    if !mask.occupancy.iter().any(|&v| v) {
        return None;
    }

    // Grids over the SDF budget (SEG parsing admits up to MAX_MASK_VOXELS,
    // far above it) are downsampled instead of dropped: a coarser — but
    // closed and correctly placed — mesh beats silently rendering nothing.
    // A downsampled voxel is occupied when any source voxel in its block is
    // (slight dilation, but thin segments survive).
    let mut step = 1usize;
    while nz
        .div_ceil(step)
        .saturating_mul(ny.div_ceil(step))
        .saturating_mul(nx.div_ceil(step))
        > MAX_SDF_VOXELS
    {
        step += 1;
    }
    let mut occupancy: std::borrow::Cow<'_, [bool]> =
        std::borrow::Cow::Borrowed(&mask.occupancy[..]);
    let mut dims = mask.dims;
    let mut spacing = mask.spacing;
    let mut origin = mask.origin_mm;
    if step > 1 {
        warn!(
            "SEG mesh: occupancy grid {n} voxels exceeds SDF budget {MAX_SDF_VOXELS} — \
             downsampling by {step}"
        );
        let (snz, sny, snx) = (nz.div_ceil(step), ny.div_ceil(step), nx.div_ceil(step));
        let mut occ = vec![false; snz * sny * snx];
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    if mask.occupancy[z * ny * nx + y * nx + x] {
                        occ[(z / step) * sny * snx + (y / step) * snx + (x / step)] = true;
                    }
                }
            }
        }
        // Downsampled voxel (0,0,0) covers source block [0, step)³, so its
        // centre sits half a block further from the mask origin.
        let half = (step - 1) as f32 * 0.5;
        occupancy = std::borrow::Cow::Owned(occ);
        dims = (snz, sny, snx);
        spacing = (dz * step as f32, dy * step as f32, dx * step as f32);
        origin = [
            mask.origin_mm[0] + half * dx,
            mask.origin_mm[1] + half * dy,
            mask.origin_mm[2] + half * dz,
        ];
    }
    let (nz, ny, nx) = dims;
    let (dz, dy, dx) = spacing;
    if nx < 2 || ny < 2 || nz < 2 {
        return None;
    }

    // d_out: distance to the nearest occupied voxel (0 inside).
    // d_in:  distance to the nearest empty voxel (0 outside).
    // sdf = d_out - d_in  → negative inside, positive outside, zero at boundary.
    let d_out = euclidean_distance_transform(&occupancy, dims, spacing, true);
    let d_in = euclidean_distance_transform(&occupancy, dims, spacing, false);

    let mut data: Vec<f32> = d_out
        .iter()
        .zip(d_in.iter())
        .map(|(&o, &i)| o - i)
        .collect();

    // Match the contour pipeline: apply a light box blur when the grid is
    // coarse to soften the reconstructed surface.
    let dims = [nx, ny, nz];
    if dx > 1.0 || dy > 1.0 || dz > 1.0 {
        data = box_blur_3d(&data, dims);
    }

    Some(SignedDistanceField {
        origin,
        spacing: [dx, dy, dz],
        dims,
        data,
    })
}

/// Exact anisotropic Euclidean distance transform (Felzenszwalb & Huttenlocher,
/// separable 1D parabola transform per axis). Returns per-voxel distance in mm
/// to the nearest *feature* voxel, where a feature is a voxel whose occupancy
/// equals `feature_occupied`. Voxel layout matches `SignedDistanceField`:
/// `index = z * ny * nx + y * nx + x`.
fn euclidean_distance_transform(
    occupancy: &[bool],
    dims: (usize, usize, usize),
    spacing: (f32, f32, f32),
    feature_occupied: bool,
) -> Vec<f32> {
    let (nz, ny, nx) = dims;
    let (dz, dy, dx) = spacing;
    // Sentinel for "no feature reached yet" — large but finite so that the
    // 1D transform arithmetic never produces NaN (INF − INF).
    const LARGE: f32 = 1.0e18;

    let mut g: Vec<f32> = occupancy
        .iter()
        .map(|&occ| if occ == feature_occupied { 0.0 } else { LARGE })
        .collect();

    // Pass 1 — along x (contiguous rows of length nx).
    g.par_chunks_mut(nx).for_each(|row| {
        let f = row.to_vec();
        dt_1d(&f, dx * dx, row);
    });

    // Pass 2 — along y (columns of length ny, stride nx, within each z slice).
    g.par_chunks_mut(nx * ny).for_each(|slice| {
        let mut f = vec![0.0f32; ny];
        let mut out = vec![0.0f32; ny];
        for x in 0..nx {
            for y in 0..ny {
                f[y] = slice[y * nx + x];
            }
            dt_1d(&f, dy * dy, &mut out);
            for y in 0..ny {
                slice[y * nx + x] = out[y];
            }
        }
    });

    // Pass 3 — along z (columns of length nz, stride nx*ny across slices).
    let slice_stride = nx * ny;
    let mut f = vec![0.0f32; nz];
    let mut out = vec![0.0f32; nz];
    for y in 0..ny {
        for x in 0..nx {
            let base = y * nx + x;
            for z in 0..nz {
                f[z] = g[z * slice_stride + base];
            }
            dt_1d(&f, dz * dz, &mut out);
            for z in 0..nz {
                g[z * slice_stride + base] = out[z];
            }
        }
    }

    // g now holds squared anisotropic distances.
    g.iter_mut().for_each(|v| *v = v.max(0.0).sqrt());
    g
}

/// 1D squared-distance transform: `out[p] = min_q ( w·(p−q)² + f[q] )`.
/// `w` is the squared axis spacing (mm²). Feature positions carry `f[q] = 0`.
fn dt_1d(f: &[f32], w: f32, out: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let sq = |i: usize| (i as f32) * (i as f32);
    // v: indices of parabolas in the lower envelope; z: envelope boundaries.
    let mut v = vec![0usize; n];
    let mut z = vec![0.0f32; n + 1];
    let mut k: usize = 0;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        loop {
            let vk = v[k];
            let s =
                ((f[q] + w * sq(q)) - (f[vk] + w * sq(vk))) / (2.0 * w * (q as f32 - vk as f32));
            if s <= z[k] && k > 0 {
                k -= 1;
            } else {
                k += 1;
                v[k] = q;
                z[k] = s;
                z[k + 1] = f32::INFINITY;
                break;
            }
        }
    }
    k = 0;
    for (q, o) in out.iter_mut().enumerate() {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let vk = v[k];
        *o = w * (q as f32 - vk as f32) * (q as f32 - vk as f32) + f[vk];
    }
}

// ── Marching tetrahedra ──────────────────────────────────────────────────────

/// Extract an iso-surface mesh at SDF = 0.
fn marching_tetrahedra(sdf: &SignedDistanceField) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    let [nx, ny, nz] = sdf.dims;
    if nx < 2 || ny < 2 || nz < 2 {
        return (Vec::new(), Vec::new());
    }

    // Each cube split into 6 tetrahedra around the (0,0,0)↔(1,1,1) diagonal.
    const TETS: [[u8; 4]; 6] = [
        [0, 6, 1, 5],
        [0, 6, 1, 2],
        [0, 6, 2, 3],
        [0, 6, 3, 7],
        [0, 6, 7, 4],
        [0, 6, 4, 5],
    ];
    // Corner local offsets (di, dj, dk) for the 8 cube corners.
    const CORNERS: [[u8; 3]; 8] = [
        [0, 0, 0], // 0
        [1, 0, 0], // 1
        [1, 1, 0], // 2
        [0, 1, 0], // 3
        [0, 0, 1], // 4
        [1, 0, 1], // 5
        [1, 1, 1], // 6
        [0, 1, 1], // 7
    ];

    type CellMesh = (Vec<[f32; 3]>, Vec<[u32; 3]>);
    let per_cell: Vec<CellMesh> = (0..(nz - 1))
        .into_par_iter()
        .map(|k| {
            let mut verts: Vec<[f32; 3]> = Vec::new();
            let mut tris: Vec<[u32; 3]> = Vec::new();
            for j in 0..(ny - 1) {
                for i in 0..(nx - 1) {
                    let mut corner_pos = [[0.0f32; 3]; 8];
                    let mut corner_val = [0.0f32; 8];
                    for c in 0..8 {
                        let [di, dj, dk] = CORNERS[c];
                        let ii = i + di as usize;
                        let jj = j + dj as usize;
                        let kk = k + dk as usize;
                        corner_pos[c] = [
                            sdf.origin[0] + ii as f32 * sdf.spacing[0],
                            sdf.origin[1] + jj as f32 * sdf.spacing[1],
                            sdf.origin[2] + kk as f32 * sdf.spacing[2],
                        ];
                        corner_val[c] = sdf.data[kk * nx * ny + jj * nx + ii];
                    }
                    for tet in &TETS {
                        let p = [
                            corner_pos[tet[0] as usize],
                            corner_pos[tet[1] as usize],
                            corner_pos[tet[2] as usize],
                            corner_pos[tet[3] as usize],
                        ];
                        let s = [
                            corner_val[tet[0] as usize],
                            corner_val[tet[1] as usize],
                            corner_val[tet[2] as usize],
                            corner_val[tet[3] as usize],
                        ];
                        emit_tet_triangles(&p, &s, &mut verts, &mut tris);
                    }
                }
            }
            (verts, tris)
        })
        .collect();

    // Concat per-cell results, fixing up index offsets.
    let mut vertices: Vec<[f32; 3]> = Vec::new();
    let mut triangles: Vec<[u32; 3]> = Vec::new();
    for (v, t) in per_cell {
        let base = vertices.len() as u32;
        vertices.extend(v);
        for tri in t {
            triangles.push([tri[0] + base, tri[1] + base, tri[2] + base]);
        }
    }
    (vertices, triangles)
}

fn emit_tet_triangles(
    p: &[[f32; 3]; 4],
    s: &[f32; 4],
    verts: &mut Vec<[f32; 3]>,
    tris: &mut Vec<[u32; 3]>,
) {
    let mask: u8 = (if s[0] < 0.0 { 1 } else { 0 })
        | (if s[1] < 0.0 { 2 } else { 0 })
        | (if s[2] < 0.0 { 4 } else { 0 })
        | (if s[3] < 0.0 { 8 } else { 0 });

    if mask == 0 || mask == 0b1111 {
        return;
    }

    let interp = |a: usize, b: usize| -> [f32; 3] {
        let sa = s[a];
        let sb = s[b];
        let denom = sa - sb;
        let t = if denom.abs() > 1e-8 { sa / denom } else { 0.5 };
        let t = t.clamp(0.0, 1.0);
        [
            p[a][0] + t * (p[b][0] - p[a][0]),
            p[a][1] + t * (p[b][1] - p[a][1]),
            p[a][2] + t * (p[b][2] - p[a][2]),
        ]
    };

    // Locate an "inside" corner of this tet; we'll use it to orient every
    // emitted triangle so its normal points outward (away from inside).
    let inside_corner = (0..4).find(|&i| s[i] < 0.0).unwrap_or(0);
    let inside_pos = p[inside_corner];

    let push_oriented = |a: [f32; 3],
                         b: [f32; 3],
                         c: [f32; 3],
                         v: &mut Vec<[f32; 3]>,
                         tlist: &mut Vec<[u32; 3]>| {
        // Triangle normal vs. direction from inside-corner to triangle centroid.
        let nx = (b[1] - a[1]) * (c[2] - a[2]) - (b[2] - a[2]) * (c[1] - a[1]);
        let ny = (b[2] - a[2]) * (c[0] - a[0]) - (b[0] - a[0]) * (c[2] - a[2]);
        let nz = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        let cx = (a[0] + b[0] + c[0]) / 3.0 - inside_pos[0];
        let cy = (a[1] + b[1] + c[1]) / 3.0 - inside_pos[1];
        let cz = (a[2] + b[2] + c[2]) / 3.0 - inside_pos[2];
        let outward = nx * cx + ny * cy + nz * cz;
        let base = v.len() as u32;
        if outward >= 0.0 {
            v.push(a);
            v.push(b);
            v.push(c);
        } else {
            v.push(a);
            v.push(c);
            v.push(b);
        }
        tlist.push([base, base + 1, base + 2]);
    };

    // Determine which edges have a sign change; emit 1 triangle (1 or 3 in)
    // or 2 triangles (2 in, quad). For each unordered edge pair (a, b) the
    // ordering of arguments to `interp` doesn't matter — `interp(a, b)`
    // returns the same point as `interp(b, a)`.
    match mask {
        // ── 1 corner inside ────────────────────────────────────────────────
        0b0001 => push_oriented(interp(0, 1), interp(0, 2), interp(0, 3), verts, tris),
        0b0010 => push_oriented(interp(1, 0), interp(1, 2), interp(1, 3), verts, tris),
        0b0100 => push_oriented(interp(2, 0), interp(2, 1), interp(2, 3), verts, tris),
        0b1000 => push_oriented(interp(3, 0), interp(3, 1), interp(3, 2), verts, tris),
        // ── 3 corners inside (= 1 corner outside) ──────────────────────────
        0b1110 => push_oriented(interp(0, 1), interp(0, 2), interp(0, 3), verts, tris),
        0b1101 => push_oriented(interp(1, 0), interp(1, 2), interp(1, 3), verts, tris),
        0b1011 => push_oriented(interp(2, 0), interp(2, 1), interp(2, 3), verts, tris),
        0b0111 => push_oriented(interp(3, 0), interp(3, 1), interp(3, 2), verts, tris),
        // ── 2 corners inside (quad → 2 triangles) ──────────────────────────
        0b0011 => {
            let q0 = interp(0, 2);
            let q1 = interp(1, 2);
            let q2 = interp(1, 3);
            let q3 = interp(0, 3);
            push_oriented(q0, q1, q2, verts, tris);
            push_oriented(q0, q2, q3, verts, tris);
        }
        0b0101 => {
            let q0 = interp(0, 1);
            let q1 = interp(2, 1);
            let q2 = interp(2, 3);
            let q3 = interp(0, 3);
            push_oriented(q0, q1, q2, verts, tris);
            push_oriented(q0, q2, q3, verts, tris);
        }
        0b1001 => {
            let q0 = interp(0, 1);
            let q1 = interp(0, 2);
            let q2 = interp(3, 2);
            let q3 = interp(3, 1);
            push_oriented(q0, q1, q2, verts, tris);
            push_oriented(q0, q2, q3, verts, tris);
        }
        0b0110 => {
            let q0 = interp(1, 0);
            let q1 = interp(2, 0);
            let q2 = interp(2, 3);
            let q3 = interp(1, 3);
            push_oriented(q0, q1, q2, verts, tris);
            push_oriented(q0, q2, q3, verts, tris);
        }
        0b1010 => {
            let q0 = interp(1, 0);
            let q1 = interp(1, 2);
            let q2 = interp(3, 2);
            let q3 = interp(3, 0);
            push_oriented(q0, q1, q2, verts, tris);
            push_oriented(q0, q2, q3, verts, tris);
        }
        0b1100 => {
            let q0 = interp(2, 0);
            let q1 = interp(2, 1);
            let q2 = interp(3, 1);
            let q3 = interp(3, 0);
            push_oriented(q0, q1, q2, verts, tris);
            push_oriented(q0, q2, q3, verts, tris);
        }
        _ => {}
    }
}

// ── BVH ──────────────────────────────────────────────────────────────────────

const BVH_LEAF_SIZE: usize = 8;

#[derive(Clone)]
struct BvhTri {
    aabb_min: [f32; 3],
    aabb_max: [f32; 3],
    centroid: [f32; 3],
    tri_index: u32,
}

#[derive(Default)]
struct BvhBuild {
    nodes: Vec<BvhNode>,
    tri_indices: Vec<u32>,
}

fn build_bvh(vertices: &[[f32; 3]], triangles: &[[u32; 3]]) -> TriangleBvh {
    if triangles.is_empty() {
        return TriangleBvh {
            nodes: Vec::new(),
            tri_indices: Vec::new(),
        };
    }

    let items: Vec<BvhTri> = triangles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let a = vertices[t[0] as usize];
            let b = vertices[t[1] as usize];
            let c = vertices[t[2] as usize];
            let aabb_min = [
                a[0].min(b[0]).min(c[0]),
                a[1].min(b[1]).min(c[1]),
                a[2].min(b[2]).min(c[2]),
            ];
            let aabb_max = [
                a[0].max(b[0]).max(c[0]),
                a[1].max(b[1]).max(c[1]),
                a[2].max(b[2]).max(c[2]),
            ];
            let centroid = [
                (aabb_min[0] + aabb_max[0]) * 0.5,
                (aabb_min[1] + aabb_max[1]) * 0.5,
                (aabb_min[2] + aabb_max[2]) * 0.5,
            ];
            BvhTri {
                aabb_min,
                aabb_max,
                centroid,
                tri_index: i as u32,
            }
        })
        .collect();

    let mut build = BvhBuild::default();
    let mut items_mut = items;
    bvh_recurse(&mut build, &mut items_mut);

    TriangleBvh {
        nodes: build.nodes,
        tri_indices: build.tri_indices,
    }
}

fn bvh_recurse(build: &mut BvhBuild, items: &mut [BvhTri]) -> i32 {
    // Aggregate AABB.
    let mut aabb_min = [f32::INFINITY; 3];
    let mut aabb_max = [f32::NEG_INFINITY; 3];
    for it in items.iter() {
        for ax in 0..3 {
            if it.aabb_min[ax] < aabb_min[ax] {
                aabb_min[ax] = it.aabb_min[ax];
            }
            if it.aabb_max[ax] > aabb_max[ax] {
                aabb_max[ax] = it.aabb_max[ax];
            }
        }
    }

    let node_idx = build.nodes.len();
    build.nodes.push(BvhNode {
        aabb_min,
        aabb_max,
        left: 0,
        right: 0,
    });

    if items.len() <= BVH_LEAF_SIZE {
        // Leaf: record the triangle index range in tri_indices.
        let start = build.tri_indices.len() as i32;
        for it in items.iter() {
            build.tri_indices.push(it.tri_index);
        }
        let end = build.tri_indices.len() as i32;
        // Mark as leaf with !start and !end (bitwise NOT, easy to detect).
        build.nodes[node_idx].left = !start;
        build.nodes[node_idx].right = !end;
        return node_idx as i32;
    }

    // Median-split on the longest axis.
    let extent = [
        aabb_max[0] - aabb_min[0],
        aabb_max[1] - aabb_min[1],
        aabb_max[2] - aabb_min[2],
    ];
    let axis = if extent[0] >= extent[1] && extent[0] >= extent[2] {
        0
    } else if extent[1] >= extent[2] {
        1
    } else {
        2
    };
    let mid = items.len() / 2;
    items.select_nth_unstable_by(mid, |a, b| {
        a.centroid[axis]
            .partial_cmp(&b.centroid[axis])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let (left_items, right_items) = items.split_at_mut(mid);

    let left_idx = bvh_recurse(build, left_items);
    let right_idx = bvh_recurse(build, right_items);
    build.nodes[node_idx].left = left_idx;
    build.nodes[node_idx].right = right_idx;
    node_idx as i32
}

// ── Plane–mesh intersection ──────────────────────────────────────────────────

/// Slice the mesh with an axis-aligned plane `axis = plane_mm` and return the
/// resulting set of 2D line segments in the corresponding view plane.
///
/// The render path slices through `intersect_mesh_with_oblique_plane` with an
/// IOP-derived basis for every orientation; this axis-aligned variant is kept
/// as the independent reference implementation the tests pin the oblique
/// slicer against.
#[cfg(test)]
pub(super) fn intersect_mesh_with_axis_plane(
    mesh: &StructureMesh,
    plane: Plane,
    plane_mm: f32,
) -> Vec<([f32; 2], [f32; 2])> {
    let axis = match plane {
        Plane::Axial => 2,
        Plane::Coronal => 1,
        Plane::Sagittal => 0,
    };
    if mesh.triangles.is_empty() || plane_mm < mesh.aabb_min[axis] || plane_mm > mesh.aabb_max[axis]
    {
        return Vec::new();
    }

    let mut segments = Vec::new();
    let mut stack: Vec<usize> = Vec::with_capacity(64);
    if !mesh.bvh.nodes.is_empty() {
        stack.push(0);
    }
    while let Some(idx) = stack.pop() {
        let node = mesh.bvh.nodes[idx];
        if plane_mm < node.aabb_min[axis] || plane_mm > node.aabb_max[axis] {
            continue;
        }
        if node.left < 0 {
            // Leaf — iterate triangles directly out of the stored vector.
            let _ = node.right; // leaf range is encoded but not used here;
            // we walk triangles by scanning all (cheap for small leaves
            // because we already culled). Use the BVH for outer test only.
            // For simplicity, ignore tri_indices and scan via the BVH's
            // aabb-tested leaf below.
            iterate_leaf_triangles(mesh, idx, |a, b, c| {
                if let Some(seg) = triangle_axis_intersection([a, b, c], axis, plane_mm) {
                    segments.push(seg);
                }
            });
        } else {
            stack.push(node.left as usize);
            stack.push(node.right as usize);
        }
    }
    segments
}

/// Slice the mesh with an oblique plane defined by `iso` (a point on the
/// plane), and 2D basis vectors `right`, `up` (each a 3D vector lying in the
/// plane). Returns segments in the (right, up) 2D coordinate system, measured
/// from `iso`.
pub(super) fn intersect_mesh_with_oblique_plane(
    mesh: &StructureMesh,
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
) -> Vec<([f32; 2], [f32; 2])> {
    if mesh.triangles.is_empty() {
        return Vec::new();
    }
    let normal = cross3(right, up);
    if dot3(normal, normal) < 1e-12 {
        return Vec::new();
    }

    // BVH cull: a node intersects the plane iff its AABB straddles the plane.
    let aabb_straddles = |min: [f32; 3], max: [f32; 3]| -> bool {
        // Project AABB corners onto normal; check if signed distances span 0.
        let mut min_s = f32::INFINITY;
        let mut max_s = f32::NEG_INFINITY;
        for ix in 0..2 {
            for iy in 0..2 {
                for iz in 0..2 {
                    let p = [
                        if ix == 0 { min[0] } else { max[0] },
                        if iy == 0 { min[1] } else { max[1] },
                        if iz == 0 { min[2] } else { max[2] },
                    ];
                    let s = dot3([p[0] - iso[0], p[1] - iso[1], p[2] - iso[2]], normal);
                    if s < min_s {
                        min_s = s;
                    }
                    if s > max_s {
                        max_s = s;
                    }
                }
            }
        }
        min_s <= 0.0 && max_s >= 0.0
    };

    let mut segments = Vec::new();
    let mut stack: Vec<usize> = Vec::with_capacity(64);
    if !mesh.bvh.nodes.is_empty() {
        stack.push(0);
    }
    while let Some(idx) = stack.pop() {
        let node = mesh.bvh.nodes[idx];
        if !aabb_straddles(node.aabb_min, node.aabb_max) {
            continue;
        }
        if node.left < 0 {
            iterate_leaf_triangles(mesh, idx, |a, b, c| {
                if let Some(seg) = triangle_oblique_intersection([a, b, c], iso, right, up, normal)
                {
                    segments.push(seg);
                }
            });
        } else {
            stack.push(node.left as usize);
            stack.push(node.right as usize);
        }
    }
    segments
}

/// Test whether `point` lies inside the closed mesh by casting a +x ray and
/// counting BVH-accelerated triangle crossings.
pub(super) fn point_in_mesh(mesh: &StructureMesh, point: [f32; 3]) -> bool {
    if mesh.triangles.is_empty() || mesh.bvh.nodes.is_empty() {
        return false;
    }
    if point[0] < mesh.aabb_min[0]
        || point[0] > mesh.aabb_max[0]
        || point[1] < mesh.aabb_min[1]
        || point[1] > mesh.aabb_max[1]
        || point[2] < mesh.aabb_min[2]
        || point[2] > mesh.aabb_max[2]
    {
        return false;
    }

    let dir = [1.0_f32, 0.0, 0.0];
    let mut hits = 0_u32;
    let mut stack: Vec<usize> = Vec::with_capacity(64);
    stack.push(0);
    while let Some(idx) = stack.pop() {
        let node = mesh.bvh.nodes[idx];
        if !ray_aabb_hit_forward(point, dir, node.aabb_min, node.aabb_max) {
            continue;
        }
        if node.left < 0 {
            let start = (!node.left) as usize;
            let end = (!node.right) as usize;
            for &tri_idx in &mesh.bvh.tri_indices[start..end] {
                let tri = mesh.triangles[tri_idx as usize];
                let a = mesh.vertices[tri[0] as usize];
                let b = mesh.vertices[tri[1] as usize];
                let c = mesh.vertices[tri[2] as usize];
                if let Some(t) = moller_trumbore(point, dir, a, b, c)
                    && t > 0.0
                {
                    hits += 1;
                }
            }
        } else {
            stack.push(node.left as usize);
            stack.push(node.right as usize);
        }
    }
    hits & 1 == 1
}

fn ray_aabb_hit_forward(o: [f32; 3], d: [f32; 3], min: [f32; 3], max: [f32; 3]) -> bool {
    let mut tmin: f32 = f32::NEG_INFINITY;
    let mut tmax: f32 = f32::INFINITY;
    for ax in 0..3 {
        if d[ax].abs() < 1e-8 {
            if o[ax] < min[ax] || o[ax] > max[ax] {
                return false;
            }
        } else {
            let inv = 1.0 / d[ax];
            let mut t1 = (min[ax] - o[ax]) * inv;
            let mut t2 = (max[ax] - o[ax]) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return false;
            }
        }
    }
    tmax >= 0.0
}

fn moller_trumbore(o: [f32; 3], d: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<f32> {
    let edge1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let edge2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let h = cross3(d, edge2);
    let det = dot3(edge1, h);
    if det.abs() < 1e-8 {
        return None;
    }
    let inv_det = 1.0 / det;
    let s = [o[0] - a[0], o[1] - a[1], o[2] - a[2]];
    let u = inv_det * dot3(s, h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross3(s, edge1);
    let v = inv_det * dot3(d, q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    Some(inv_det * dot3(edge2, q))
}

/// Walk the triangles owned by a leaf BVH node and invoke `f` for each.
fn iterate_leaf_triangles(
    mesh: &StructureMesh,
    node_idx: usize,
    mut f: impl FnMut([f32; 3], [f32; 3], [f32; 3]),
) {
    let node = mesh.bvh.nodes[node_idx];
    let start = (!node.left) as usize;
    let end = (!node.right) as usize;
    for i in start..end {
        let tri_idx = mesh.bvh.tri_indices[i] as usize;
        let t = mesh.triangles[tri_idx];
        f(
            mesh.vertices[t[0] as usize],
            mesh.vertices[t[1] as usize],
            mesh.vertices[t[2] as usize],
        );
    }
}

/// Axis-aligned plane intersection with a triangle.
/// Returns one segment in the in-plane 2D coordinates, or None if no crossing.
#[cfg(test)]
fn triangle_axis_intersection(
    tri: [[f32; 3]; 3],
    axis: usize,
    plane_mm: f32,
) -> Option<([f32; 2], [f32; 2])> {
    let s = [
        tri[0][axis] - plane_mm,
        tri[1][axis] - plane_mm,
        tri[2][axis] - plane_mm,
    ];
    let sign_count = (s[0] > 0.0) as i32 + (s[1] > 0.0) as i32 + (s[2] > 0.0) as i32;
    if sign_count == 0 || sign_count == 3 {
        return None;
    }

    // Find the two edges that cross. An edge (a, b) crosses iff s[a] and s[b]
    // have opposite signs (or one is exactly zero).
    let mut pts: [[f32; 3]; 2] = [[0.0; 3]; 2];
    let mut n = 0;
    for (a, b) in [(0, 1), (1, 2), (2, 0)] {
        let sa = s[a];
        let sb = s[b];
        if (sa > 0.0) != (sb > 0.0) {
            let denom = sa - sb;
            let t = if denom.abs() > 1e-8 { sa / denom } else { 0.5 };
            let p = [
                tri[a][0] + t * (tri[b][0] - tri[a][0]),
                tri[a][1] + t * (tri[b][1] - tri[a][1]),
                tri[a][2] + t * (tri[b][2] - tri[a][2]),
            ];
            if n < 2 {
                pts[n] = p;
                n += 1;
            }
        }
    }
    if n < 2 {
        return None;
    }

    let project = |p: [f32; 3]| -> [f32; 2] {
        match axis {
            0 => [p[1], p[2]], // sagittal: (y, z)
            1 => [p[0], p[2]], // coronal:  (x, z)
            _ => [p[0], p[1]], // axial:    (x, y)
        }
    };
    Some((project(pts[0]), project(pts[1])))
}

/// Oblique plane intersection with a triangle.
fn triangle_oblique_intersection(
    tri: [[f32; 3]; 3],
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    normal: [f32; 3],
) -> Option<([f32; 2], [f32; 2])> {
    let s = [
        dot3(
            [tri[0][0] - iso[0], tri[0][1] - iso[1], tri[0][2] - iso[2]],
            normal,
        ),
        dot3(
            [tri[1][0] - iso[0], tri[1][1] - iso[1], tri[1][2] - iso[2]],
            normal,
        ),
        dot3(
            [tri[2][0] - iso[0], tri[2][1] - iso[1], tri[2][2] - iso[2]],
            normal,
        ),
    ];
    let sign_count = (s[0] > 0.0) as i32 + (s[1] > 0.0) as i32 + (s[2] > 0.0) as i32;
    if sign_count == 0 || sign_count == 3 {
        return None;
    }

    let mut pts: [[f32; 3]; 2] = [[0.0; 3]; 2];
    let mut n = 0;
    for (a, b) in [(0, 1), (1, 2), (2, 0)] {
        let sa = s[a];
        let sb = s[b];
        if (sa > 0.0) != (sb > 0.0) {
            let denom = sa - sb;
            let t = if denom.abs() > 1e-8 { sa / denom } else { 0.5 };
            let p = [
                tri[a][0] + t * (tri[b][0] - tri[a][0]),
                tri[a][1] + t * (tri[b][1] - tri[a][1]),
                tri[a][2] + t * (tri[b][2] - tri[a][2]),
            ];
            if n < 2 {
                pts[n] = p;
                n += 1;
            }
        }
    }
    if n < 2 {
        return None;
    }

    let right_len = dot3(right, right).max(1e-12).sqrt();
    let up_len = dot3(up, up).max(1e-12).sqrt();
    let project = |p: [f32; 3]| -> [f32; 2] {
        let off = [p[0] - iso[0], p[1] - iso[1], p[2] - iso[2]];
        [dot3(off, right) / right_len, dot3(off, up) / up_len]
    };
    Some((project(pts[0]), project(pts[1])))
}

// ── Volume (divergence theorem) ──────────────────────────────────────────────

fn mesh_volume_mm3(vertices: &[[f32; 3]], triangles: &[[u32; 3]]) -> f32 {
    let mut sum = 0.0f64;
    for t in triangles {
        let a = vertices[t[0] as usize];
        let b = vertices[t[1] as usize];
        let c = vertices[t[2] as usize];
        // Signed volume of tet (origin, a, b, c) = (a · (b × c)) / 6.
        let bxc = [
            b[1] * c[2] - b[2] * c[1],
            b[2] * c[0] - b[0] * c[2],
            b[0] * c[1] - b[1] * c[0],
        ];
        let v =
            a[0] as f64 * bxc[0] as f64 + a[1] as f64 * bxc[1] as f64 + a[2] as f64 * bxc[2] as f64;
        sum += v / 6.0;
    }
    sum.abs() as f32
}

// ── Helpers ──────────────────────────────────────────────────────────────────

fn compute_aabb(vertices: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for v in vertices {
        for ax in 0..3 {
            if v[ax] < min[ax] {
                min[ax] = v[ax];
            }
            if v[ax] > max[ax] {
                max[ax] = v[ax];
            }
        }
    }
    (min, max)
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SamplingGeometry, SamplingGeometrySource};

    /// Stack of axial circles approximating a sphere.
    /// Returns `(resolved_contours, center, radius)`.
    fn synthetic_sphere(
        center: [f32; 3],
        radius: f32,
        n_slices: usize,
        n_vertices: usize,
    ) -> Vec<ResolvedContourSampling> {
        let mut out = Vec::new();
        let geometry = SamplingGeometry {
            source: SamplingGeometrySource::ReferencedImage,
            image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            image_position: Some([0.0, 0.0, 0.0]),
            pixel_spacing: Some((1.0, 1.0)),
            slice_spacing: Some(2.0 * radius / n_slices as f32),
        };
        for i in 0..n_slices {
            // Skip the polar caps (radius would be ~0); start one step in.
            let t = (i as f32 + 0.5) / n_slices as f32; // 0..1
            let z = center[2] - radius + 2.0 * radius * t;
            let r = (radius * radius - (z - center[2]).powi(2)).max(0.0).sqrt();
            if r < 1e-3 {
                continue;
            }
            let mut points = Vec::with_capacity(n_vertices);
            for k in 0..n_vertices {
                let a = (k as f32) * (std::f32::consts::TAU / n_vertices as f32);
                points.push([center[0] + r * a.cos(), center[1] + r * a.sin(), z]);
            }
            out.push(ResolvedContourSampling {
                contour_index: i,
                points_mm: points,
                geometry: geometry.clone(),
                plane_offset_mm: z,
            });
        }
        out
    }

    fn segment_endpoints_2d(segments: &[([f32; 2], [f32; 2])]) -> Vec<[f32; 2]> {
        let mut out = Vec::with_capacity(segments.len() * 2);
        for (a, b) in segments {
            out.push(*a);
            out.push(*b);
        }
        out
    }

    #[test]
    fn sphere_axial_slice_is_near_circle() {
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let segments = intersect_mesh_with_axis_plane(&mesh, Plane::Axial, center[2]);
        assert!(!segments.is_empty(), "axial slice produced no segments");

        let mut max_dev: f32 = 0.0;
        for p in segment_endpoints_2d(&segments) {
            let d = ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2)).sqrt();
            let dev = (d - radius).abs();
            if dev > max_dev {
                max_dev = dev;
            }
        }
        // Bound accounts for: 64-gon vs. circle approximation in the source
        // contour (~0.05 mm), 1 mm SDF grid quantization (~0.5 mm), and
        // marching-tetrahedra reconstruction error (~0.5–1 mm).
        assert!(
            max_dev < 2.0,
            "axial slice max radial deviation {} mm > 2.0",
            max_dev,
        );
    }

    #[test]
    fn sphere_coronal_slice_is_smooth_circle() {
        // The stair-step regression check: with the old binary-mask pipeline,
        // a coronal slice through stacked-circle contours produced 1-voxel
        // jumps between z-slices. After SDF + marching tetrahedra, the slice
        // should be a smooth (x, z) circle.
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let segments = intersect_mesh_with_axis_plane(&mesh, Plane::Coronal, center[1]);
        assert!(!segments.is_empty(), "coronal slice produced no segments");

        let mut max_dev: f32 = 0.0;
        for p in segment_endpoints_2d(&segments) {
            let d = ((p[0] - center[0]).powi(2) + (p[1] - center[2]).powi(2)).sqrt();
            let dev = (d - radius).abs();
            if dev > max_dev {
                max_dev = dev;
            }
        }
        // Coronal smoothness target: < 2 mm. The old stair-step code would
        // typically show deviations on the order of the slice spacing (2 mm
        // here) on every alternating step — much larger than this bound when
        // measured as max radial deviation around the full circle.
        assert!(
            max_dev < 2.0,
            "coronal slice max radial deviation {} mm > 2.0",
            max_dev,
        );
    }

    #[test]
    fn sphere_mesh_volume_within_five_percent() {
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let expected = (4.0 / 3.0) * std::f32::consts::PI * radius.powi(3);
        let ratio = mesh.voxel_mm3 / expected;
        assert!(
            (0.95..=1.05).contains(&ratio),
            "mesh volume {} mm³ outside 5% of analytical {} mm³ (ratio {})",
            mesh.voxel_mm3,
            expected,
            ratio,
        );
    }

    /// Fill a padded occupancy grid with a solid sphere and check the SEG
    /// voxel-mask reconstruction recovers a mesh with ~correct volume — the
    /// counterpart to `sphere_mesh_volume_within_five_percent` for the SEG path.
    fn synthetic_sphere_mask(radius: f32, spacing: (f32, f32, f32)) -> SegMask {
        let (dz, dy, dx) = spacing;
        // Grid comfortably brackets the sphere, centred, with an empty border.
        let nx = (2.0 * radius / dx).ceil() as usize + 5;
        let ny = (2.0 * radius / dy).ceil() as usize + 5;
        let nz = (2.0 * radius / dz).ceil() as usize + 5;
        let origin = [0.0f32, 0.0, 0.0];
        let center = [
            origin[0] + (nx as f32 - 1.0) * 0.5 * dx,
            origin[1] + (ny as f32 - 1.0) * 0.5 * dy,
            origin[2] + (nz as f32 - 1.0) * 0.5 * dz,
        ];
        let mut occupancy = vec![false; nx * ny * nz];
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    let p = [
                        origin[0] + x as f32 * dx,
                        origin[1] + y as f32 * dy,
                        origin[2] + z as f32 * dz,
                    ];
                    let d2 = (p[0] - center[0]).powi(2)
                        + (p[1] - center[1]).powi(2)
                        + (p[2] - center[2]).powi(2);
                    if d2 <= radius * radius {
                        occupancy[z * ny * nx + y * nx + x] = true;
                    }
                }
            }
        }
        SegMask {
            origin_mm: origin,
            spacing,
            dims: (nz, ny, nx),
            occupancy,
        }
    }

    #[test]
    fn seg_mask_sphere_volume_within_ten_percent() {
        let radius = 20.0;
        let mask = synthetic_sphere_mask(radius, (1.0, 1.0, 1.0));
        let mesh = build_structure_mesh_from_mask(&mask).expect("seg sphere mesh");

        let expected = (4.0 / 3.0) * std::f32::consts::PI * radius.powi(3);
        let ratio = mesh.voxel_mm3 / expected;
        // Slightly looser than the contour path: voxelizing a sphere onto a
        // 1 mm grid quantizes the boundary before reconstruction.
        assert!(
            (0.90..=1.10).contains(&ratio),
            "seg mask mesh volume {} mm³ outside 10% of analytical {} mm³ (ratio {})",
            mesh.voxel_mm3,
            expected,
            ratio,
        );
    }

    #[test]
    fn seg_mask_sphere_axial_slice_is_near_circle() {
        let radius = 20.0;
        let mask = synthetic_sphere_mask(radius, (1.0, 1.0, 1.0));
        let (nz, ny, nx) = mask.dims;
        let center = [
            (nx as f32 - 1.0) * 0.5,
            (ny as f32 - 1.0) * 0.5,
            (nz as f32 - 1.0) * 0.5,
        ];
        let mesh = build_structure_mesh_from_mask(&mask).expect("seg sphere mesh");
        let segments = intersect_mesh_with_axis_plane(&mesh, Plane::Axial, center[2]);
        assert!(!segments.is_empty(), "axial seg slice produced no segments");

        let mut max_dev: f32 = 0.0;
        for (a, b) in &segments {
            for p in [a, b] {
                let d = ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2)).sqrt();
                max_dev = max_dev.max((d - radius).abs());
            }
        }
        assert!(
            max_dev < 2.5,
            "axial seg slice max radial deviation {max_dev} mm > 2.5",
        );
    }

    /// The structure overlay renders through the oblique slicer for every
    /// orientation, so an identity-IOP (canonical) basis must reproduce the
    /// axis-plane slicer exactly — the HFS regression pin.
    #[test]
    fn oblique_slice_with_canonical_basis_matches_axis_slice() {
        let center = [50.0, 60.0, 70.0];
        let resolved = synthetic_sphere(center, 20.0, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        let axis = intersect_mesh_with_axis_plane(&mesh, Plane::Axial, center[2]);
        let oblique = intersect_mesh_with_oblique_plane(
            &mesh,
            [0.0, 0.0, center[2]],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        assert_eq!(axis.len(), oblique.len());
        for ((a0, a1), (b0, b1)) in axis.iter().zip(oblique.iter()) {
            for (a, b) in [(a0, b0), (a1, b1)] {
                assert!(
                    (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4,
                    "axis {a:?} vs oblique {b:?}"
                );
            }
        }
    }

    /// FFS axial basis (`fixed = −z`, `u = −x`): slicing the sphere with the
    /// projected plane offset must land the circle at the mirrored-correct
    /// voxel-grid coordinates.
    #[test]
    fn ffs_basis_slice_of_sphere_is_mirrored_circle() {
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);
        let mesh = build_structure_mesh(&resolved, (2.0, 1.0, 1.0)).expect("sphere mesh");

        // iso = fixed · plane_mm with fixed = [0,0,−1], plane_mm = −center.z.
        let segments = intersect_mesh_with_oblique_plane(
            &mesh,
            [0.0, 0.0, center[2]],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        assert!(!segments.is_empty(), "FFS basis slice produced no segments");

        let (cu, cv) = (-center[0], center[1]);
        for p in segment_endpoints_2d(&segments) {
            let d = ((p[0] - cu).powi(2) + (p[1] - cv).powi(2)).sqrt();
            assert!(
                (d - radius).abs() < 2.0,
                "point {p:?} not on the mirrored circle around ({cu}, {cv})"
            );
        }
    }

    /// A contour set whose SDF grid exceeds the voxel budget must yield a
    /// coarsened mesh instead of `None` (the old behaviour silently dropped
    /// the mesh, leaving large ROIs like BODY on the layered per-contour
    /// fallback forever).
    #[test]
    fn oversized_sdf_grid_coarsens_instead_of_failing() {
        let center = [50.0, 60.0, 70.0];
        let radius = 20.0;
        let resolved = synthetic_sphere(center, radius, 21, 64);

        // This sphere needs a ~48×48×24 grid at full (2,1,1) mm spacing —
        // well past a 20k budget, which the old code answered with None.
        let sdf = build_sdf_with_budget(&resolved, (2.0, 1.0, 1.0), 20_000)
            .expect("coarsened SDF must build");
        assert!(
            sdf.dims[0] * sdf.dims[1] * sdf.dims[2] <= 20_000,
            "coarsened grid {:?} still over budget",
            sdf.dims
        );

        let mesh = mesh_from_sdf(sdf).expect("mesh from coarsened SDF");
        for (ax, &expected) in center.iter().enumerate() {
            let c = (mesh.aabb_min[ax] + mesh.aabb_max[ax]) * 0.5;
            assert!(
                (c - expected).abs() < 3.0,
                "axis {ax}: coarsened mesh centre {c} not near {expected}"
            );
        }
    }

    /// A SEG occupancy grid above the SDF budget must be downsampled into a
    /// usable mesh rather than silently rendering nothing.
    #[test]
    fn oversized_seg_mask_downsamples_instead_of_failing() {
        let radius = 90.0;
        // ~185³ ≈ 6.3M voxels > MAX_SDF_VOXELS → downsample step 2.
        let mask = synthetic_sphere_mask(radius, (1.0, 1.0, 1.0));
        let (nz, ny, nx) = mask.dims;
        assert!(
            nx * ny * nz > MAX_SDF_VOXELS,
            "test mask must exceed budget"
        );

        let mesh = build_structure_mesh_from_mask(&mask).expect("downsampled SEG mesh");
        let (dz, dy, dx) = mask.spacing;
        let center = [
            mask.origin_mm[0] + (nx as f32 - 1.0) * 0.5 * dx,
            mask.origin_mm[1] + (ny as f32 - 1.0) * 0.5 * dy,
            mask.origin_mm[2] + (nz as f32 - 1.0) * 0.5 * dz,
        ];
        for (ax, &expected) in center.iter().enumerate() {
            let c = (mesh.aabb_min[ax] + mesh.aabb_max[ax]) * 0.5;
            assert!(
                (c - expected).abs() < 3.0,
                "axis {ax}: downsampled mesh centre {c} not near {expected}"
            );
        }
        let expected = (4.0 / 3.0) * std::f32::consts::PI * radius.powi(3);
        let ratio = mesh.voxel_mm3 / expected;
        assert!(
            (0.85..=1.15).contains(&ratio),
            "downsampled mesh volume ratio {ratio} outside 15% of analytical"
        );
    }
}
