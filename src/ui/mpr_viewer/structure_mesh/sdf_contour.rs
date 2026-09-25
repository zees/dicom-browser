// ── SDF construction (RTSTRUCT contours) ─────────────────────────────────────

use log::warn;
use rayon::prelude::*;

use super::super::geometry::{cross3, dot3, normalize3};
use super::super::types::ResolvedContourSampling;
use super::types::{SignedDistanceField, StackFrame};

pub(super) const MAX_SDF_VOXELS: usize = 5_000_000;

/// Cosine threshold (~2.6°) above which a contour stack counts as axial: its
/// normal is close enough to +z that the world-axis fast path is used unchanged.
const NEAR_AXIAL_DOT: f32 = 0.999;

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

    // Tilted (HDSS) contour stacks are reconstructed in their own orthonormal
    // frame so the axis-aligned grid brackets the contour planes snugly; the
    // resulting mesh vertices are rotated back to volume-local mm after
    // marching (see `mesh_from_sdf`). Near-axial stacks return `None` and take
    // the world-axis path below unchanged (grid + output bit-identical).
    let frame = derive_stack_frame(resolved);
    let local: Option<Vec<Vec<[f32; 3]>>> = frame.map(|f| {
        resolved
            .iter()
            .map(|r| {
                r.points_mm
                    .iter()
                    .map(|p| [dot3(*p, f.u), dot3(*p, f.v), dot3(*p, f.w)])
                    .collect()
            })
            .collect()
    });
    // Contour points in grid coordinates: local (stack-frame) when tilted, else
    // the original world points. The `None` path only allocates references.
    let views: Vec<&[[f32; 3]]> = match &local {
        Some(l) => l.iter().map(|v| v.as_slice()).collect(),
        None => resolved.iter().map(|r| r.points_mm.as_slice()).collect(),
    };

    // ── 1. Bounding box (grid coords) across all contour points ─────────────
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for poly in &views {
        for p in *poly {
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
    // Half-z spacing recovers sub-slice detail; in-plane spacing unchanged.
    let mut spacing = [dx, dy, dz * 0.5];
    let mut margin = 2.0 * dx.max(dy).max(dz);
    // A structure only a few image pixels across would be rounded away by that
    // grid (a 3 mm sphere on 1 mm pixels loses a quarter of its volume), so a
    // small one gets a finer grid instead. A large one is left exactly as is,
    // and so is a small one whose finer grid would exceed the voxel budget (a
    // long, thin ROI) — the budget fallbacks below assume the image grid.
    if let Some(fine) = fine_sdf_spacing(min, max)
        && spacing.iter().any(|&s| s > fine)
    {
        let sp = spacing.map(|s| s.min(fine));
        let m = 2.0 * sp[0].max(sp[1]).max(sp[2]);
        let cells: f64 = (0..3)
            .map(|i| ((max[i] - min[i] + 2.0 * m) / sp[i]).ceil() as f64 + 1.0)
            .product();
        if cells <= max_voxels as f64 {
            spacing = sp;
            margin = m;
        }
    }
    let lo = [min[0] - margin, min[1] - margin, min[2] - margin];
    let hi = [max[0] + margin, max[1] + margin, max[2] + margin];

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

    // ── 3. Group contours by their stack-normal plane ───────────────────────
    // Each (z_mm, list-of-polygons) tuple is one contour plane. In grid coords
    // the third component is the projection onto the stack normal (world z for
    // the axial fast path, `dot(p, w)` for a tilted stack).
    //
    // The polygons of one plane are XOR-combined (see `build_2d_sdf_slice`), so
    // the tolerance must never merge two *recorded* planes: on a contour stack
    // denser than the image slices, nested rings from neighbouring planes would
    // cancel each other. It is therefore capped by the contour plane gap too.
    let plane_tol = 0.25 * dz.min(contour_plane_gap(&views).unwrap_or(dz));
    let mut planes: Vec<(f32, Vec<&[[f32; 3]]>)> = Vec::new();
    for poly in &views {
        if poly.len() < 3 {
            continue;
        }
        let z_mm = poly[0][2];
        let mut inserted = false;
        for (existing_z, polys) in planes.iter_mut() {
            if (*existing_z - z_mm).abs() <= plane_tol {
                polys.push(*poly);
                inserted = true;
                break;
            }
        }
        if !inserted {
            planes.push((z_mm, vec![*poly]));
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
        frame,
    })
}

/// Grid cells a structure should span across its narrower in-plane extent.
/// The surface is then resolved to a few percent of its size.
const MIN_SDF_CELLS_ACROSS: f32 = 30.0;
/// Never refine the SDF grid below this; it also bounds the cost of tiny ROIs.
const MIN_SDF_SPACING_MM: f32 = 0.1;

/// The SDF spacing a structure with contour bounding box `min..max` (grid
/// coordinates, the stack normal third) needs to span [`MIN_SDF_CELLS_ACROSS`]
/// cells in-plane, or `None` for a degenerate outline. Callers only ever use it
/// to make the image-derived spacing finer, never coarser.
fn fine_sdf_spacing(min: [f32; 3], max: [f32; 3]) -> Option<f32> {
    let across = (max[0] - min[0]).min(max[1] - min[1]);
    (across > 0.0).then(|| (across / MIN_SDF_CELLS_ACROSS).max(MIN_SDF_SPACING_MM))
}

/// Median gap (mm) between the distinct heights of the contours along the grid
/// z axis (the stack normal), taken at each polygon's first point. Gaps below
/// 0.05 mm are float noise within one plane and are ignored. `None` when all
/// contours lie on a single plane.
fn contour_plane_gap(views: &[&[[f32; 3]]]) -> Option<f32> {
    let mut heights: Vec<f32> = views
        .iter()
        .filter(|poly| poly.len() >= 3)
        .map(|poly| poly[0][2])
        .collect();
    heights.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut gaps: Vec<f32> = heights
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|g| *g > 0.05)
        .collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(gaps[gaps.len() / 2])
}

/// Derive the contour stack's orthonormal frame `(u, v, w)`, with `w` the stack
/// normal. Returns `None` for near-axial stacks (use the world-axis fast path)
/// or underdetermined input — never panics; degenerate cases fall back or bail.
fn derive_stack_frame(resolved: &[ResolvedContourSampling]) -> Option<StackFrame> {
    // Preferred: the IOP carried by the sampling geometry (HDSS Source Pixel
    // Planes or the referenced image). Re-derive the normal from the cosines;
    // DICOM direction cosines can drift from exact orthonormality in f32.
    let iop_w = resolved
        .iter()
        .find_map(|r| r.geometry.image_orientation)
        .map(|iop| {
            let col = normalize3([iop[0], iop[1], iop[2]]);
            let row = normalize3([iop[3], iop[4], iop[5]]);
            normalize3(cross3(col, row))
        })
        .filter(|w| dot3(*w, *w) >= 0.5);

    let w = match iop_w {
        Some(w) => w,
        None => {
            // Fallback: area-weighted average of per-contour Newell normals,
            // each flipped into the first contour's hemisphere before summing.
            let mut acc = [0.0f32; 3];
            let mut reference: Option<[f32; 3]> = None;
            for r in resolved {
                let Some(mut n) = newell_normal(&r.points_mm) else {
                    continue;
                };
                match reference {
                    Some(rf) if dot3(n, rf) < 0.0 => n = [-n[0], -n[1], -n[2]],
                    Some(_) => {}
                    None => reference = Some(n),
                }
                acc = [acc[0] + n[0], acc[1] + n[1], acc[2] + n[2]];
            }
            let w = normalize3(acc);
            if dot3(w, w) < 0.5 {
                return None;
            }
            w
        }
    };

    // Flip into the +z hemisphere so the near-axial test is sign-stable.
    let w = if w[2] < 0.0 { [-w[0], -w[1], -w[2]] } else { w };
    if w[2].abs() >= NEAR_AXIAL_DOT {
        return None; // Axial enough — keep the world-axis fast path.
    }

    // Any orthonormal in-plane basis works; the mesh is rotated back through the
    // same (u, v, w) afterwards, so the in-plane orientation is immaterial.
    let mut u = cross3([0.0, 0.0, 1.0], w);
    if dot3(u, u) < 1e-6 {
        u = cross3([1.0, 0.0, 0.0], w);
    }
    let u = normalize3(u);
    let v = normalize3(cross3(w, u));
    if dot3(u, u) < 0.5 || dot3(v, v) < 0.5 {
        return None;
    }
    Some(StackFrame { u, v, w })
}

/// Newell's-method normal of one polygon (magnitude proportional to area).
/// `None` when the polygon is degenerate (fewer than 3 points or ~zero area).
fn newell_normal(points: &[[f32; 3]]) -> Option<[f32; 3]> {
    if points.len() < 3 {
        return None;
    }
    let mut n = [0.0f32; 3];
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    (dot3(n, n) > 1e-12).then_some(n)
}

/// Compute a 2D signed-distance slice for a single axial contour plane.
/// Result is stored row-major in `(nx, ny)`.
///
/// The plane's polygons are combined by **even-odd parity** (XOR), not union:
/// a polygon nested in another is a hole, one nested in that an island again.
/// This is how RTSTRUCT encodes excluded interiors — flagged
/// `CLOSEDPLANAR_XOR` or, as most producers do, as plain nested
/// `CLOSED_PLANAR` contours — and it is a no-op for keyholes (one polygon) and
/// disjoint islands. The XOR region's boundary is a subset of all polygon
/// edges, so the nearest edge of any polygon gives the distance magnitude.
fn build_2d_sdf_slice(
    polys: &[&[[f32; 3]]],
    origin: [f32; 3],
    spacing: [f32; 3],
    nx: usize,
    ny: usize,
) -> Vec<f32> {
    let polys_xy: Vec<Vec<[f32; 2]>> = polys
        .iter()
        .filter(|poly| poly.len() >= 3)
        .map(|poly| poly.iter().map(|p| [p[0], p[1]]).collect())
        .collect();

    let mut slice = vec![f32::INFINITY; nx * ny];
    slice.par_chunks_mut(nx).enumerate().for_each(|(j, row)| {
        let y_mm = origin[1] + j as f32 * spacing[1];
        for (i, cell) in row.iter_mut().enumerate() {
            let x_mm = origin[0] + i as f32 * spacing[0];
            let mut inside = false;
            let mut best_d2 = f32::INFINITY;
            for poly in &polys_xy {
                inside ^= crossing_parity(x_mm, y_mm, poly);
                best_d2 = best_d2.min(min_dist2_to_polygon(x_mm, y_mm, poly));
            }
            let d = best_d2.sqrt();
            *cell = if inside { -d } else { d };
        }
    });
    slice
}

/// Signed distance from a point to a closed polygon in 2D.
/// Negative inside, positive outside; magnitude is the Euclidean distance to
/// the polygon boundary.
#[cfg(test)]
fn signed_distance_to_polygon(px: f32, py: f32, poly: &[[f32; 2]]) -> f32 {
    if poly.len() < 3 {
        return f32::INFINITY;
    }
    let d = min_dist2_to_polygon(px, py, poly).sqrt();
    if crossing_parity(px, py, poly) { -d } else { d }
}

/// Even-odd ray test: whether `(px, py)` lies inside the closed polygon.
fn crossing_parity(px: f32, py: f32, poly: &[[f32; 2]]) -> bool {
    let Some(&last) = poly.last() else {
        return false;
    };
    let mut inside = false;
    let mut b = last;
    for &a in poly {
        let [ax, ay] = a;
        let [bx, by] = b;
        // The denominator must keep its sign: `(py - ay) / (by - ay)` is the
        // edge parameter of the crossing and lies in [0, 1) exactly because
        // `py` sits between `ay` and `by`. Taking `.abs()` mirrors the crossing
        // about `ax` on every *descending* edge, which flips the parity in a
        // band up to the edge's full horizontal extent wide — the source of
        // artificial notches and slice-wise spurs on contours with long,
        // near-horizontal edges. The surrounding condition already excludes
        // horizontal edges (`ay == by`), so the difference is never zero and
        // needs no epsilon guard.
        if (ay > py) != (by > py) {
            let x_int = (bx - ax) * (py - ay) / (by - ay) + ax;
            if px < x_int {
                inside = !inside;
            }
        }
        b = a;
    }
    inside
}

/// Squared Euclidean distance from `(px, py)` to the closed polygon's boundary.
fn min_dist2_to_polygon(px: f32, py: f32, poly: &[[f32; 2]]) -> f32 {
    let Some(&last) = poly.last() else {
        return f32::INFINITY;
    };
    let mut min_d2 = f32::INFINITY;
    let mut b = last;
    for &a in poly {
        let [ax, ay] = a;
        let [bx, by] = b;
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
        min_d2 = min_d2.min(dxp * dxp + dyp * dyp);
        b = a;
    }
    min_d2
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

#[cfg(test)]
mod tests {
    use super::{build_2d_sdf_slice, signed_distance_to_polygon};

    /// Two nested circles on one plane form a ring (even-odd), not a disc:
    /// outside at the centre, inside in the wall, outside beyond it.
    #[test]
    fn donut_slice_is_a_ring() {
        let circle = |r: f32| -> Vec<[f32; 3]> {
            (0..96)
                .map(|k| {
                    let a = k as f32 * (std::f32::consts::TAU / 96.0);
                    [r * a.cos(), r * a.sin(), 0.0]
                })
                .collect()
        };
        let (outer, inner) = (circle(20.0), circle(10.0));
        // 1 mm grid over [-30, 30]² → cell (i, j) sits at (i − 30, j − 30).
        let (nx, ny) = (61, 61);
        let slice = build_2d_sdf_slice(
            &[outer.as_slice(), inner.as_slice()],
            [-30.0, -30.0, 0.0],
            [1.0, 1.0, 1.0],
            nx,
            ny,
        );
        let at = |x: usize, y: usize| slice[(y + 30) * nx + x + 30];
        let centre = at(0, 0);
        assert!(
            (centre - 10.0).abs() < 0.1,
            "centre is 10 mm outside: {centre}"
        );
        let wall = at(15, 0);
        assert!((wall + 5.0).abs() < 0.1, "r=15 is 5 mm inside: {wall}");
        let beyond = at(25, 0);
        assert!((beyond - 5.0).abs() < 0.1, "r=25 is 5 mm outside: {beyond}");
    }

    /// A right triangle whose hypotenuse is the only slanted edge. Wound
    /// clockwise, that hypotenuse is *descending* for a ray at y = 5, which is
    /// exactly the case an absolute-valued denominator got wrong: the crossing
    /// was mirrored from x = 5 to x = 15, so points in the band 5 < x < 15 were
    /// reported as outside.
    #[test]
    fn inside_test_is_winding_independent() {
        let cw = [[10.0, 10.0], [10.0, 0.0], [0.0, 0.0]];
        let ccw = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];

        for (name, poly) in [("cw", &cw), ("ccw", &ccw)] {
            // (8, 5) is inside (y < x, y > 0, x < 10); nearest edge is the
            // vertical one at x = 10, so the signed distance is -2.
            let d = signed_distance_to_polygon(8.0, 5.0, poly);
            assert!(d < 0.0, "{name}: (8,5) must be inside, got {d}");
            assert!((d + 2.0).abs() < 1e-4, "{name}: expected -2, got {d}");

            // (2, 5) is outside (above the hypotenuse), 3/sqrt(2) mm from it.
            let d = signed_distance_to_polygon(2.0, 5.0, poly);
            assert!(d > 0.0, "{name}: (2,5) must be outside, got {d}");
            assert!(
                (d - 3.0 / 2.0_f32.sqrt()).abs() < 1e-4,
                "{name}: expected 2.121, got {d}",
            );
        }
    }

    /// A long, near-horizontal edge is where the mirrored crossing produced the
    /// widest band of wrong sign — the "spurs" seen on clinical contours. Every
    /// sample along the interior of this quad must come back negative.
    #[test]
    fn near_horizontal_edge_keeps_interior_inside() {
        // Quad with a top edge sloping gently from (0, 20) to (40, 22).
        let poly = [[0.0, 0.0], [40.0, 0.0], [40.0, 22.0], [0.0, 20.0]];
        let reversed: Vec<[f32; 2]> = poly.iter().rev().copied().collect();

        for (name, p) in [("fwd", &poly[..]), ("rev", &reversed[..])] {
            for i in 1..40 {
                let x = i as f32;
                // Stay a millimetre below the sloping top edge.
                let y_top = 20.0 + x * (2.0 / 40.0);
                for y in [1.0, y_top * 0.5, y_top - 1.0] {
                    let d = signed_distance_to_polygon(x, y, p);
                    assert!(d < 0.0, "{name}: ({x},{y}) must be inside, got {d}");
                }
            }
        }
    }
}
