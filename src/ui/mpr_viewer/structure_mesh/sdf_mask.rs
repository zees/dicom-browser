// ── SDF construction from a binary voxel mask ────────────────────────────────

use log::warn;
use rayon::prelude::*;

use crate::model::SegMask;

use super::sdf_contour::{MAX_SDF_VOXELS, box_blur_3d};
use super::types::SignedDistanceField;

/// Build a signed-distance field from a DICOM Segmentation binary occupancy
/// grid. Negative inside the segment, positive outside; the zero level sits on
/// the occupied/empty voxel boundary. Uses an exact anisotropic Euclidean
/// distance transform so coronal / sagittal reslices come out smooth rather
/// than stair-stepped.
///
/// The grid is padded with one empty voxel on every side: a mask cropped to
/// its occupied voxels (the phantom's ROIs, SEGs whose frames stop at the
/// segment) touches its own edge, and without the border the field would
/// never cross zero there, leaving the mesh open where the ROI touches the
/// edge.
pub(super) fn build_sdf_from_mask(mask: &SegMask) -> Option<SignedDistanceField> {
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
    while (nz.div_ceil(step) + 2)
        .saturating_mul(ny.div_ceil(step) + 2)
        .saturating_mul(nx.div_ceil(step) + 2)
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
    // One empty voxel round the grid, so the surface closes at its edge.
    let (nz, ny, nx) = dims;
    let (pz, py, px) = (nz + 2, ny + 2, nx + 2);
    let mut padded = vec![false; pz * py * px];
    for z in 0..nz {
        for y in 0..ny {
            let src = z * ny * nx + y * nx;
            let dst = (z + 1) * py * px + (y + 1) * px + 1;
            padded[dst..dst + nx].copy_from_slice(&occupancy[src..src + nx]);
        }
    }
    let (dz, dy, dx) = spacing;
    let occupancy = padded;
    let dims = (pz, py, px);
    let origin = [origin[0] - dx, origin[1] - dy, origin[2] - dz];
    let (nz, ny, nx) = dims;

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
        // SEG masks are already patient-axis-aligned voxel grids.
        frame: None,
    })
}

/// Exact anisotropic Euclidean distance transform (Felzenszwalb & Huttenlocher,
/// separable 1D parabola transform per axis). Returns per-voxel distance in mm
/// to the nearest *feature* voxel, where a feature is a voxel whose occupancy
/// equals `feature_occupied`. Voxel layout matches `SignedDistanceField`:
/// `index = z * ny * nx + y * nx + x`.
pub(in crate::ui::mpr_viewer) fn euclidean_distance_transform(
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
