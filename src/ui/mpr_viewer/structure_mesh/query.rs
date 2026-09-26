// ── Plane–mesh intersection ──────────────────────────────────────────────────
//
// BVH leaf encoding contract (see `types::BvhNode`): a node is a leaf iff
// `node.left < 0`, in which case the triangle-index range owned by the leaf
// is `[!node.left, !node.right)` into `TriangleBvh::tri_indices` (bitwise
// NOT, not negation — recovered with `!node.left` / `!node.right`).
// Non-leaf nodes store child node indices directly in `left`/`right` (≥ 0).

use super::super::geometry::{cross3, dot3};
#[cfg(test)]
use super::super::types::Plane;
use super::types::StructureMesh;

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
pub(in crate::ui::mpr_viewer) fn intersect_mesh_with_oblique_plane(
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

/// Test whether `point` lies inside the closed mesh by casting a ray and
/// counting BVH-accelerated triangle crossings (odd = inside). The direction
/// is deliberately oblique — see the comment on `dir` below.
pub(in crate::ui::mpr_viewer) fn point_in_mesh(mesh: &StructureMesh, point: [f32; 3]) -> bool {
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

    // Deliberately oblique: `(1/√3, 1/√6, 1/√2)`, unit length with no zero
    // component. An axis-aligned ray is a trap here — the mesh is reconstructed
    // by marching an axis-aligned SDF grid, so its triangles lie in grid-aligned
    // planes and share grid-aligned edges. Any caller whose query points are
    // commensurate with that grid (the DVH lattice is: dose spacing subdivided
    // by an integer) then puts sample after sample exactly on a triangle plane
    // or on a ray that grazes a shared edge, double-counting the crossing and
    // flipping the parity. That is systematic, not measure-zero: it rejected
    // ~40 % of a sphere's interior. An oblique direction has no such
    // relationship to the grid.
    const INV_SQRT3: f32 = 0.577_350_26;
    const INV_SQRT6: f32 = 0.408_248_3;
    const INV_SQRT2: f32 = 0.707_106_77;
    let dir = [INV_SQRT3, INV_SQRT6, INV_SQRT2];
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

/// Every `t > 0` at which the ray `origin + t·dir` meets a mesh triangle,
/// sorted ascending. Hits closer than `merge_eps` (in `t`) are merged into one:
/// a ray through a shared edge or vertex meets every triangle there, and
/// counting each would flip the inside/outside parity.
///
/// For a scanline test (inside = odd number of crossings before a point) the
/// origin must lie outside the mesh. Unlike [`point_in_mesh`] the direction is
/// the caller's, so a caller on a grid-aligned lattice should offset its rays
/// off that lattice and treat an odd total as a failed ray.
pub(in crate::ui::mpr_viewer) fn ray_mesh_crossings(
    mesh: &StructureMesh,
    origin: [f32; 3],
    dir: [f32; 3],
    merge_eps: f32,
) -> Vec<f32> {
    let mut hits: Vec<f32> = Vec::new();
    if mesh.triangles.is_empty() || mesh.bvh.nodes.is_empty() {
        return hits;
    }
    let mut stack: Vec<usize> = Vec::with_capacity(64);
    stack.push(0);
    while let Some(idx) = stack.pop() {
        let node = mesh.bvh.nodes[idx];
        if !ray_aabb_hit_forward(origin, dir, node.aabb_min, node.aabb_max) {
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
                if let Some(t) = moller_trumbore(origin, dir, a, b, c)
                    && t > 0.0
                {
                    hits.push(t);
                }
            }
        } else {
            stack.push(node.left as usize);
            stack.push(node.right as usize);
        }
    }
    hits.sort_by(f32::total_cmp);
    hits.dedup_by(|b, a| *b - *a < merge_eps);
    hits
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
