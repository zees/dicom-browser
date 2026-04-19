// ---------------------------------------------------------------------------
// Pure geometric / mathematical primitives — no egui, no volume types.
// ---------------------------------------------------------------------------

use super::types::Plane;

// ── Vector arithmetic ────────────────────────────────────────────────────────

#[inline]
pub(super) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0]*b[0] + a[1]*b[1] + a[2]*b[2]
}

#[inline]
pub(super) fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub(super) fn scale3(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
pub(super) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0]]
}

#[inline]
pub(super) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let n2 = dot3(v, v);
    if n2 <= 1e-12 { return [0.0, 0.0, 0.0]; }
    let inv = n2.sqrt().recip();
    [v[0]*inv, v[1]*inv, v[2]*inv]
}

// ── IOP helpers ──────────────────────────────────────────────────────────────

pub(super) fn is_identity_axial_iop(iop: [f32; 6]) -> bool {
    const EPS: f32 = 1e-4;
    (iop[0] - 1.0).abs() <= EPS
        && iop[1].abs() <= EPS
        && iop[2].abs() <= EPS
        && iop[3].abs() <= EPS
        && (iop[4] - 1.0).abs() <= EPS
        && iop[5].abs() <= EPS
}

// ── Polygon / rasterisation helpers ─────────────────────────────────────────

pub(super) fn point_in_polygon(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > py) != (yj > py) {
            let denom = (yj - yi).abs().max(1e-6);
            let x_int = (xj - xi) * (py - yi) / denom + xi;
            if px < x_int { inside = !inside; }
        }
        j = i;
    }
    inside
}

pub(super) fn polygon_covers_cell(cell_u: f32, cell_v: f32, poly: &[(f32, f32)]) -> bool {
    const SAMPLE_POINTS: [(f32, f32); 9] = [
        (0.5, 0.5),
        (0.0, 0.0),
        (1.0, 0.0),
        (0.0, 1.0),
        (1.0, 1.0),
        (0.5, 0.0),
        (0.0, 0.5),
        (1.0, 0.5),
        (0.5, 1.0),
    ];

    SAMPLE_POINTS.iter().any(|(du, dv)| {
        point_in_polygon(cell_u + du, cell_v + dv, poly)
    }) || polygon_intersects_cell_edges(cell_u, cell_v, poly)
}

fn polygon_intersects_cell_edges(cell_u: f32, cell_v: f32, poly: &[(f32, f32)]) -> bool {
    let cell_edges = [
        ((cell_u, cell_v), (cell_u + 1.0, cell_v)),
        ((cell_u + 1.0, cell_v), (cell_u + 1.0, cell_v + 1.0)),
        ((cell_u + 1.0, cell_v + 1.0), (cell_u, cell_v + 1.0)),
        ((cell_u, cell_v + 1.0), (cell_u, cell_v)),
    ];

    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        for (edge_start, edge_end) in cell_edges {
            if line_segments_intersect(a, b, edge_start, edge_end) {
                return true;
            }
        }
    }

    false
}

pub(super) fn line_segments_intersect(
    a0: (f32, f32),
    a1: (f32, f32),
    b0: (f32, f32),
    b1: (f32, f32),
) -> bool {
    fn orient(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
        (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
    }

    fn on_segment(a: (f32, f32), b: (f32, f32), p: (f32, f32)) -> bool {
        let min_x = a.0.min(b.0) - 1e-4;
        let max_x = a.0.max(b.0) + 1e-4;
        let min_y = a.1.min(b.1) - 1e-4;
        let max_y = a.1.max(b.1) + 1e-4;
        p.0 >= min_x && p.0 <= max_x && p.1 >= min_y && p.1 <= max_y
    }

    let o1 = orient(a0, a1, b0);
    let o2 = orient(a0, a1, b1);
    let o3 = orient(b0, b1, a0);
    let o4 = orient(b0, b1, a1);

    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return true;
    }

    (o1.abs() <= 1e-4 && on_segment(a0, a1, b0))
        || (o2.abs() <= 1e-4 && on_segment(a0, a1, b1))
        || (o3.abs() <= 1e-4 && on_segment(b0, b1, a0))
        || (o4.abs() <= 1e-4 && on_segment(b0, b1, a1))
}

// ── Oblique voxel / plane intersection ───────────────────────────────────────

pub(super) fn oblique_plane_steps(
    row_vec: [f32; 3],
    col_vec: [f32; 3],
    slice_vec: [f32; 3],
    plane: Plane,
) -> Option<(f32, f32)> {
    let projected = [
        project_vector_to_view_plane(row_vec, plane),
        project_vector_to_view_plane(col_vec, plane),
        project_vector_to_view_plane(slice_vec, plane),
    ];

    let mut u_step = f32::INFINITY;
    let mut v_step = f32::INFINITY;
    for [u, v] in projected {
        if u.abs() > 1e-4 {
            u_step = u_step.min(u.abs());
        }
        if v.abs() > 1e-4 {
            v_step = v_step.min(v.abs());
        }
    }
    if !u_step.is_finite() || !v_step.is_finite() {
        return None;
    }
    Some((u_step, v_step))
}

pub(super) fn voxel_corners(
    origin: [f32; 3],
    row_vec: [f32; 3],
    col_vec: [f32; 3],
    slice_vec: [f32; 3],
) -> [[f32; 3]; 8] {
    let rc = add3(row_vec, col_vec);
    let rs = add3(row_vec, slice_vec);
    let cs = add3(col_vec, slice_vec);
    let rcs = add3(rc, slice_vec);
    [
        origin,
        add3(origin, row_vec),
        add3(origin, col_vec),
        add3(origin, rc),
        add3(origin, slice_vec),
        add3(origin, rs),
        add3(origin, cs),
        add3(origin, rcs),
    ]
}

pub(super) fn intersect_voxel_with_view_plane(
    corners: &[[f32; 3]; 8],
    plane: Plane,
    plane_mm: f32,
) -> Vec<[f32; 2]> {
    const EDGES: [(usize, usize); 12] = [
        (0, 1), (0, 2), (0, 4),
        (1, 3), (1, 5),
        (2, 3), (2, 6),
        (3, 7),
        (4, 5), (4, 6),
        (5, 7),
        (6, 7),
    ];
    let axis = match plane {
        Plane::Axial => 2,
        Plane::Coronal => 1,
        Plane::Sagittal => 0,
    };
    let mut points = Vec::new();
    for (a_idx, b_idx) in EDGES {
        let a = corners[a_idx];
        let b = corners[b_idx];
        let da = a[axis] - plane_mm;
        let db = b[axis] - plane_mm;
        if da.abs() <= 1e-4 && db.abs() <= 1e-4 {
            push_unique_plane_point(&mut points, project_point_to_view_plane(a, plane));
            push_unique_plane_point(&mut points, project_point_to_view_plane(b, plane));
            continue;
        }
        if da.abs() <= 1e-4 {
            push_unique_plane_point(&mut points, project_point_to_view_plane(a, plane));
            continue;
        }
        if db.abs() <= 1e-4 {
            push_unique_plane_point(&mut points, project_point_to_view_plane(b, plane));
            continue;
        }
        if da * db > 0.0 {
            continue;
        }
        let t = da / (da - db);
        let intersection = [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
        ];
        push_unique_plane_point(&mut points, project_point_to_view_plane(intersection, plane));
    }
    sort_polygon_points(&mut points);
    points
}

pub(super) fn project_point_to_view_plane(point: [f32; 3], plane: Plane) -> [f32; 2] {
    match plane {
        Plane::Axial => [point[0], point[1]],
        Plane::Coronal => [point[0], point[2]],
        Plane::Sagittal => [point[1], point[2]],
    }
}

pub(super) fn project_vector_to_view_plane(vector: [f32; 3], plane: Plane) -> [f32; 2] {
    match plane {
        Plane::Axial => [vector[0], vector[1]],
        Plane::Coronal => [vector[0], vector[2]],
        Plane::Sagittal => [vector[1], vector[2]],
    }
}

pub(super) fn push_unique_plane_point(points: &mut Vec<[f32; 2]>, point: [f32; 2]) {
    if points.iter().any(|existing| {
        (existing[0] - point[0]).abs() <= 1e-4 && (existing[1] - point[1]).abs() <= 1e-4
    }) {
        return;
    }
    points.push(point);
}

fn sort_polygon_points(points: &mut Vec<[f32; 2]>) {
    if points.len() < 3 {
        return;
    }
    let center = points.iter().fold([0.0f32, 0.0f32], |mut acc, point| {
        acc[0] += point[0];
        acc[1] += point[1];
        acc
    });
    let inv_len = 1.0 / points.len() as f32;
    let centroid = [center[0] * inv_len, center[1] * inv_len];
    points.sort_by(|a, b| {
        let angle_a = (a[1] - centroid[1]).atan2(a[0] - centroid[0]);
        let angle_b = (b[1] - centroid[1]).atan2(b[0] - centroid[0]);
        angle_a.partial_cmp(&angle_b).unwrap_or(std::cmp::Ordering::Equal)
    });
}

pub(super) fn extract_boundary_segments_from_plane_mask(
    plane_mask: &[u8],
    width: usize,
    height: usize,
    u_step: f32,
    v_step: f32,
    u_origin: f32,
    v_origin: f32,
) -> Vec<([f32; 2], [f32; 2])> {
    let mut segments = Vec::new();

    let is_set = |row: isize, col: isize| -> bool {
        if row < 0 || col < 0 {
            return false;
        }
        let (row_u, col_u) = (row as usize, col as usize);
        if row_u >= height || col_u >= width {
            return false;
        }
        plane_mask[row_u * width + col_u] != 0
    };

    for row in 0..height {
        for col in 0..width {
            if plane_mask[row * width + col] == 0 {
                continue;
            }
            let um = u_origin + col as f32 * u_step + u_step * 0.5;
            let vm = v_origin + row as f32 * v_step + v_step * 0.5;
            let row_i = row as isize;
            let col_i = col as isize;
            let u0 = um - u_step * 0.5;
            let u1 = um + u_step * 0.5;
            let v0 = vm - v_step * 0.5;
            let v1 = vm + v_step * 0.5;
            if !is_set(row_i - 1, col_i) { segments.push(([u0, v0], [u1, v0])); }
            if !is_set(row_i + 1, col_i) { segments.push(([u0, v1], [u1, v1])); }
            if !is_set(row_i, col_i - 1) { segments.push(([u0, v0], [u0, v1])); }
            if !is_set(row_i, col_i + 1) { segments.push(([u1, v0], [u1, v1])); }
        }
    }

    segments
}
