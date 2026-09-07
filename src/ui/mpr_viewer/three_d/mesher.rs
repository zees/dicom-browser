// ── Marching-tetrahedra mesher and the scalar-field helpers it runs on ───────
//
// The mesh extractor itself, plus the two field operations every strategy in
// `iso.rs` reaches for before calling it: a box blur and an Otsu split. All of
// it is pure and flat — `&[f32]` in the layout `iso.rs` builds
// (`index = k * nx * ny + j * nx + i`) — and none of it knows what modality
// produced the numbers.

use crate::ui::mpr_viewer::structure_mesh::StructureMesh;

use super::SurfaceMesh;
use super::camera::{cross, dot, normalize};

/// The downsampled working grid and where its voxels sit in patient space —
/// everything `extract_iso_mesh` needs besides the field itself.
#[derive(Clone, Copy)]
pub(super) struct IsoGrid {
    pub(super) dims: [usize; 3],
    pub(super) spacing: [f32; 3],
    pub(super) origin: [f32; 3],
    pub(super) iop: [f32; 6],
}

impl IsoGrid {
    /// Mesh a signed distance field at its zero level.
    ///
    /// **The field is negated on the way in.** `extract_iso_mesh` treats
    /// *above* threshold as inside; an SDF is negative there. Passing it
    /// unnegated yields an inside-out surface that still renders happily,
    /// which is exactly the class of bug that never announces itself.
    pub(super) fn mesh_sdf(&self, sdf: &[f32]) -> Option<SurfaceMesh> {
        let field: Vec<f32> = sdf.iter().map(|d| -d).collect();
        extract_iso_mesh(&field, self.dims, self.spacing, self.origin, self.iop, 0.0)
    }
}

// NOTE: near-duplicate of `structure_mesh::box_blur_3d`, but that copy blurs
// an SDF (negative = inside) while this one blurs raw HU samples — kept
// separate per the file-split instructions; a future cleanup pass could look
// at unifying them.
/// One pass of a 3×3×3 mean box filter over a row-major (x, y, z) volume.
/// Boundary samples clamp to the nearest in-bounds voxel.
pub(super) fn box_blur_3d(input: &[f32], dims: [usize; 3]) -> Vec<f32> {
    use rayon::prelude::*;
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

/// Compute an Otsu threshold over `data`. Returns the value that maximizes the
/// between-class variance of the bimodal foreground/background histogram —
/// the right cut to separate dark background (air, signal void) from tissue
/// for modalities without a calibrated scale (MR, PET, …).
pub(super) fn otsu_threshold(data: &[f32]) -> f32 {
    otsu_threshold_below(data, f32::INFINITY)
}

/// The same split, computed over the values **strictly below `upper`** only.
///
/// Applying it to the darker class of a previous split is how a three-mode
/// histogram gets its *lower* boundary. MR needs that: a single split on a body
/// that fills the field of view lands between mid-grey tissue and bright fluid
/// or fat, not between air and the patient — see
/// [`super::mr_surface::body_threshold`].
pub(super) fn otsu_threshold_below(data: &[f32], upper: f32) -> f32 {
    if data.is_empty() {
        return 0.0;
    }
    let admits = |v: f32| v.is_finite() && v < upper;

    // Find min/max in a single pass.
    let mut min = f32::INFINITY;
    let mut max = f32::NEG_INFINITY;
    for &v in data {
        if admits(v) {
            if v < min {
                min = v;
            }
            if v > max {
                max = v;
            }
        }
    }
    if !min.is_finite() || !max.is_finite() || max <= min {
        return 0.0;
    }

    const BINS: usize = 256;
    let range = max - min;
    let scale = (BINS - 1) as f32 / range;
    let mut hist = [0u64; BINS];
    let mut n: u64 = 0;
    for &v in data {
        if !admits(v) {
            continue;
        }
        let b = ((v - min) * scale).round().clamp(0.0, (BINS - 1) as f32) as usize;
        hist[b] += 1;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }

    // Total intensity (weighted sum of bin indices) and incremental Otsu loop.
    let total_mu: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| i as f64 * c as f64)
        .sum();
    let n_f = n as f64;

    let mut w_b: f64 = 0.0; // weight of background class
    let mut sum_b: f64 = 0.0; // weighted sum of background class
    let mut best_var: f64 = -1.0;
    let mut best_bin: usize = 0;
    for (i, &c) in hist.iter().enumerate() {
        w_b += c as f64;
        if w_b <= 0.0 || w_b >= n_f {
            continue;
        }
        sum_b += i as f64 * c as f64;
        let w_f = n_f - w_b;
        let mu_b = sum_b / w_b;
        let mu_f = (total_mu - sum_b) / w_f;
        let between = w_b * w_f * (mu_b - mu_f).powi(2);
        if between > best_var {
            best_var = between;
            best_bin = i;
        }
    }
    min + (best_bin as f32 / scale)
}

pub(super) fn extract_iso_mesh(
    data: &[f32],
    dims: [usize; 3],
    spacing: [f32; 3],
    origin: [f32; 3],
    iop: [f32; 6],
    threshold: f32,
) -> Option<SurfaceMesh> {
    let [nx, ny, nz] = dims;
    if nx < 2 || ny < 2 || nz < 2 {
        return None;
    }

    // Voxel-index → patient-LPS basis (same convention as
    // geometry::voxel_to_patient): iop[0..3] is the direction of increasing
    // column index, iop[3..6] of increasing row index. (col, row, normal) is
    // right-handed by construction, so triangle winding is preserved.
    let col_dir = normalize([iop[0], iop[1], iop[2]]);
    let row_dir = normalize([iop[3], iop[4], iop[5]]);
    let plane_normal = cross(col_dir, row_dir);
    let (col_dir, row_dir, plane_normal) = if dot(plane_normal, plane_normal) < 0.5 {
        ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
    } else {
        (col_dir, row_dir, plane_normal)
    };

    // Marching tetrahedra: each cube split into 6 tets around the (0,0,0)↔(1,1,1)
    // diagonal. Identical decomposition to structure_mesh::marching_tetrahedra,
    // but operating on threshold-shifted HU samples instead of a precomputed SDF.
    const TETS: [[u8; 4]; 6] = [
        [0, 6, 1, 5],
        [0, 6, 1, 2],
        [0, 6, 2, 3],
        [0, 6, 3, 7],
        [0, 6, 7, 4],
        [0, 6, 4, 5],
    ];
    const CORNERS: [[u8; 3]; 8] = [
        [0, 0, 0],
        [1, 0, 0],
        [1, 1, 0],
        [0, 1, 0],
        [0, 0, 1],
        [1, 0, 1],
        [1, 1, 1],
        [0, 1, 1],
    ];

    use rayon::prelude::*;
    type CellMesh = (Vec<[f32; 3]>, Vec<u32>);
    let per_slab: Vec<CellMesh> = (0..(nz - 1))
        .into_par_iter()
        .map(|k| {
            let mut verts: Vec<[f32; 3]> = Vec::new();
            let mut idx: Vec<u32> = Vec::new();
            for j in 0..(ny - 1) {
                for i in 0..(nx - 1) {
                    let mut corner_pos = [[0.0f32; 3]; 8];
                    let mut corner_val = [0.0f32; 8];
                    for c in 0..8 {
                        let [di, dj, dk] = CORNERS[c];
                        let ii = i + di as usize;
                        let jj = j + dj as usize;
                        let kk = k + dk as usize;
                        let u = ii as f32 * spacing[0];
                        let v = jj as f32 * spacing[1];
                        let w = kk as f32 * spacing[2];
                        corner_pos[c] = [
                            origin[0] + u * col_dir[0] + v * row_dir[0] + w * plane_normal[0],
                            origin[1] + u * col_dir[1] + v * row_dir[1] + w * plane_normal[1],
                            origin[2] + u * col_dir[2] + v * row_dir[2] + w * plane_normal[2],
                        ];
                        // threshold-shifted so the iso-surface is at s = 0.
                        corner_val[c] = data[kk * nx * ny + jj * nx + ii] - threshold;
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
                        // The bone iso-surface has positive=inside (HU above threshold
                        // is bone), so we invert the sign convention compared to the
                        // structure_mesh marching code (which uses negative=inside).
                        let s = [-s[0], -s[1], -s[2], -s[3]];
                        emit_tet_triangles(&p, &s, &mut verts, &mut idx);
                    }
                }
            }
            (verts, idx)
        })
        .collect();

    let mut vertices: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for (v, t) in per_slab {
        let base = vertices.len() as u32;
        vertices.extend(v);
        indices.extend(t.into_iter().map(|i| i + base));
    }
    if indices.is_empty() {
        return None;
    }

    // Per-vertex smooth normals via accumulated face normals.
    let mut normals = vec![[0.0f32; 3]; vertices.len()];
    for tri in indices.chunks_exact(3) {
        let a = vertices[tri[0] as usize];
        let b = vertices[tri[1] as usize];
        let c = vertices[tri[2] as usize];
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for &vi in tri.iter() {
            let vi = vi as usize;
            normals[vi][0] += n[0];
            normals[vi][1] += n[1];
            normals[vi][2] += n[2];
        }
    }
    for n in normals.iter_mut() {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-6 {
            n[0] /= len;
            n[1] /= len;
            n[2] /= len;
        }
    }

    Some(SurfaceMesh {
        vertices,
        normals,
        indices,
    })
}

// NOTE: near-duplicate of `structure_mesh::emit_tet_triangles`, but that copy
// uses negative=inside for its SDF while this one is threshold-shifted HU with
// the sign flipped by the caller — kept separate per the file-split
// instructions; a future cleanup pass could look at unifying them.
fn emit_tet_triangles(
    p: &[[f32; 3]; 4],
    s: &[f32; 4],
    verts: &mut Vec<[f32; 3]>,
    idx: &mut Vec<u32>,
) {
    // Negative = inside (matches structure_mesh convention after sign-flip above).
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

    let inside_corner = (0..4).find(|&i| s[i] < 0.0).unwrap_or(0);
    let inside_pos = p[inside_corner];

    let push_oriented =
        |a: [f32; 3], b: [f32; 3], c: [f32; 3], v: &mut Vec<[f32; 3]>, i: &mut Vec<u32>| {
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
            i.push(base);
            i.push(base + 1);
            i.push(base + 2);
        };

    match mask {
        0b0001 => push_oriented(interp(0, 1), interp(0, 2), interp(0, 3), verts, idx),
        0b0010 => push_oriented(interp(1, 0), interp(1, 2), interp(1, 3), verts, idx),
        0b0100 => push_oriented(interp(2, 0), interp(2, 1), interp(2, 3), verts, idx),
        0b1000 => push_oriented(interp(3, 0), interp(3, 1), interp(3, 2), verts, idx),
        0b1110 => push_oriented(interp(0, 1), interp(0, 2), interp(0, 3), verts, idx),
        0b1101 => push_oriented(interp(1, 0), interp(1, 2), interp(1, 3), verts, idx),
        0b1011 => push_oriented(interp(2, 0), interp(2, 1), interp(2, 3), verts, idx),
        0b0111 => push_oriented(interp(3, 0), interp(3, 1), interp(3, 2), verts, idx),
        0b0011 => {
            let q0 = interp(0, 2);
            let q1 = interp(1, 2);
            let q2 = interp(1, 3);
            let q3 = interp(0, 3);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b0101 => {
            let q0 = interp(0, 1);
            let q1 = interp(2, 1);
            let q2 = interp(2, 3);
            let q3 = interp(0, 3);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b1001 => {
            let q0 = interp(0, 1);
            let q1 = interp(0, 2);
            let q2 = interp(3, 2);
            let q3 = interp(3, 1);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b0110 => {
            let q0 = interp(1, 0);
            let q1 = interp(2, 0);
            let q2 = interp(2, 3);
            let q3 = interp(1, 3);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b1010 => {
            let q0 = interp(1, 0);
            let q1 = interp(1, 2);
            let q2 = interp(3, 2);
            let q3 = interp(3, 0);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        0b1100 => {
            let q0 = interp(2, 0);
            let q1 = interp(2, 1);
            let q2 = interp(3, 1);
            let q3 = interp(3, 0);
            push_oriented(q0, q1, q2, verts, idx);
            push_oriented(q0, q2, q3, verts, idx);
        }
        _ => {}
    }
}

/// Convert a `StructureMesh` to a `SurfaceMesh` while translating every vertex
/// by `offset`. RT structure contours are stored relative to the CT origin, so
/// the renderer (which lives in absolute patient LPS) needs `offset = vol.origin`.
pub(in crate::ui::mpr_viewer) fn structure_to_surface_with_offset(
    mesh: &StructureMesh,
    offset: [f32; 3],
) -> SurfaceMesh {
    let mut normals = vec![[0.0f32; 3]; mesh.vertices.len()];
    for tri in &mesh.triangles {
        let a = mesh.vertices[tri[0] as usize];
        let b = mesh.vertices[tri[1] as usize];
        let c = mesh.vertices[tri[2] as usize];
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for &vi in tri.iter() {
            let vi = vi as usize;
            normals[vi][0] += n[0];
            normals[vi][1] += n[1];
            normals[vi][2] += n[2];
        }
    }
    for n in normals.iter_mut() {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-6 {
            n[0] /= len;
            n[1] /= len;
            n[2] /= len;
        }
    }
    let vertices: Vec<[f32; 3]> = mesh
        .vertices
        .iter()
        .map(|p| [p[0] + offset[0], p[1] + offset[1], p[2] + offset[2]])
        .collect();
    let indices: Vec<u32> = mesh
        .triangles
        .iter()
        .flat_map(|t| [t[0], t[1], t[2]])
        .collect();
    SurfaceMesh {
        vertices,
        normals,
        indices,
    }
}
