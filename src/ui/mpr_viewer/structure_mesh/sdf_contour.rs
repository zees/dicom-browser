// ── SDF construction (RTSTRUCT contours) ─────────────────────────────────────

use log::warn;
use rayon::prelude::*;

use super::super::types::ResolvedContourSampling;
use super::types::SignedDistanceField;

pub(super) const MAX_SDF_VOXELS: usize = 5_000_000;

/// Build an axis-aligned signed-distance field that brackets all contours.
pub(super) fn build_sdf(
    resolved: &[ResolvedContourSampling],
    ct_spacing: (f32, f32, f32),
) -> Option<SignedDistanceField> {
    build_sdf_with_budget(resolved, ct_spacing, MAX_SDF_VOXELS)
}

/// `build_sdf` with an explicit voxel budget so tests can exercise the
/// grid-coarsening path without allocating multi-million-voxel grids.
pub(super) fn build_sdf_with_budget(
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

/// Shared with `sdf_mask::build_sdf_from_mask` — a light 3D box blur applied
/// when the grid is coarse to soften the reconstructed surface.
pub(super) fn box_blur_3d(input: &[f32], dims: [usize; 3]) -> Vec<f32> {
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
