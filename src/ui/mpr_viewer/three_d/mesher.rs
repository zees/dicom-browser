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

/// Voxel-index → patient-LPS basis `[col, row, normal]` (same convention as
/// geometry::voxel_to_patient): iop[0..3] is the direction of increasing
/// column index, iop[3..6] of increasing row index. (col, row, normal) is
/// right-handed by construction, so triangle winding is preserved. A
/// degenerate IOP falls back to the identity.
pub(super) fn patient_basis(iop: [f32; 6]) -> [[f32; 3]; 3] {
    let col_dir = normalize([iop[0], iop[1], iop[2]]);
    let row_dir = normalize([iop[3], iop[4], iop[5]]);
    let plane_normal = cross(col_dir, row_dir);
    if dot(plane_normal, plane_normal) < 0.5 {
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
    } else {
        [col_dir, row_dir, plane_normal]
    }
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

    let [col_dir, row_dir, plane_normal] = patient_basis(iop);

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
    debug_assert!(
        nx * ny * nz <= u32::MAX as usize,
        "grid too large for u32 node ids"
    );
    let per_slab: Vec<SlabMesh> = (0..(nz - 1))
        .into_par_iter()
        .map(|k| {
            let mut slab = SlabMesh::default();
            for j in 0..(ny - 1) {
                for i in 0..(nx - 1) {
                    let mut corner_pos = [[0.0f32; 3]; 8];
                    let mut corner_val = [0.0f32; 8];
                    let mut corner_id = [0u32; 8];
                    let mut any_in = false;
                    let mut any_out = false;
                    for c in 0..8 {
                        let [di, dj, dk] = CORNERS[c];
                        let ii = i + di as usize;
                        let jj = j + dj as usize;
                        let kk = k + dk as usize;
                        let node = kk * nx * ny + jj * nx + ii;
                        // threshold-shifted so the iso-surface is at s = 0.
                        // Positive = inside here (HU above threshold is bone),
                        // so the sign is flipped for `emit_tet_triangles`,
                        // which uses the structure_mesh convention
                        // (negative = inside).
                        let s = threshold - data[node];
                        corner_val[c] = s;
                        corner_id[c] = node as u32;
                        if s < 0.0 {
                            any_in = true;
                        } else {
                            any_out = true;
                        }
                        let u = ii as f32 * spacing[0];
                        let v = jj as f32 * spacing[1];
                        let w = kk as f32 * spacing[2];
                        corner_pos[c] = [
                            origin[0] + u * col_dir[0] + v * row_dir[0] + w * plane_normal[0],
                            origin[1] + u * col_dir[1] + v * row_dir[1] + w * plane_normal[1],
                            origin[2] + u * col_dir[2] + v * row_dir[2] + w * plane_normal[2],
                        ];
                    }
                    // The vast majority of cells do not straddle the surface.
                    if !(any_in && any_out) {
                        continue;
                    }
                    for tet in &TETS {
                        let t = [
                            tet[0] as usize,
                            tet[1] as usize,
                            tet[2] as usize,
                            tet[3] as usize,
                        ];
                        let p = [
                            corner_pos[t[0]],
                            corner_pos[t[1]],
                            corner_pos[t[2]],
                            corner_pos[t[3]],
                        ];
                        let s = [
                            corner_val[t[0]],
                            corner_val[t[1]],
                            corner_val[t[2]],
                            corner_val[t[3]],
                        ];
                        let ids = [
                            corner_id[t[0]],
                            corner_id[t[1]],
                            corner_id[t[2]],
                            corner_id[t[3]],
                        ];
                        emit_tet_triangles(&p, &s, &ids, &mut slab);
                    }
                }
            }
            slab
        })
        .collect();

    let (vertices, indices) = weld_slabs(per_slab);
    if indices.is_empty() {
        return None;
    }
    let normals = vertex_normals(&vertices, &indices);
    Some(SurfaceMesh {
        vertices,
        normals,
        indices,
    })
}

/// One Z-slab's worth of marching-tetrahedra output, welded within the slab.
///
/// Every surface vertex lies on a grid edge, so the edge — the pair of grid
/// node ids it joins — is the vertex's identity. Interning by that key is what
/// turns the mesher's triangle soup into a connected mesh: neighbouring
/// triangles share vertices, so accumulated face normals really are smooth and
/// the surface can be relaxed as a surface ([`taubin_smooth`]).
#[derive(Default)]
struct SlabMesh {
    verts: Vec<[f32; 3]>,
    keys: Vec<u64>,
    idx: Vec<u32>,
    lookup: std::collections::HashMap<u64, u32>,
}

impl SlabMesh {
    fn intern(&mut self, key: u64, pos: [f32; 3]) -> u32 {
        *self.lookup.entry(key).or_insert_with(|| {
            self.verts.push(pos);
            self.keys.push(key);
            (self.verts.len() - 1) as u32
        })
    }
}

/// Join the per-slab meshes into one, merging the vertices adjacent slabs both
/// emitted on their shared plane, and drop triangles that collapsed to a line
/// or a point (a sample exactly on the threshold).
fn weld_slabs(slabs: Vec<SlabMesh>) -> (Vec<[f32; 3]>, Vec<u32>) {
    use rayon::prelude::*;
    let total: usize = slabs.iter().map(|s| s.verts.len()).sum();
    let mut all_verts: Vec<[f32; 3]> = Vec::with_capacity(total);
    let mut order: Vec<(u64, u32)> = Vec::with_capacity(total);
    let mut raw_idx: Vec<u32> = Vec::with_capacity(slabs.iter().map(|s| s.idx.len()).sum());
    for slab in slabs {
        let base = all_verts.len() as u32;
        order.extend(
            slab.keys
                .iter()
                .enumerate()
                .map(|(i, &k)| (k, base + i as u32)),
        );
        all_verts.extend(slab.verts);
        raw_idx.extend(slab.idx.into_iter().map(|i| i + base));
    }
    order.par_sort_unstable();

    let mut remap = vec![0u32; total];
    let mut vertices: Vec<[f32; 3]> = Vec::with_capacity(total);
    let mut last_key = None;
    for (key, i) in order {
        if last_key != Some(key) {
            vertices.push(all_verts[i as usize]);
            last_key = Some(key);
        }
        remap[i as usize] = (vertices.len() - 1) as u32;
    }

    let mut indices: Vec<u32> = Vec::with_capacity(raw_idx.len());
    for tri in raw_idx.chunks_exact(3) {
        let (a, b, c) = (
            remap[tri[0] as usize],
            remap[tri[1] as usize],
            remap[tri[2] as usize],
        );
        if a != b && b != c && a != c {
            indices.extend([a, b, c]);
        }
    }
    (vertices, indices)
}

/// Per-vertex normals: area-weighted sum of the adjoining face normals.
fn vertex_normals(vertices: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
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
    normals
}

/// Relax a welded mesh with Taubin's λ|μ scheme: `iterations` pairs of a
/// shrinking and a slightly stronger inflating umbrella step.
///
/// This is the smoothing to use when the surface must stay where the data put
/// it. Blurring the *field* before thresholding moves an off-centre iso-level
/// (bone at 250 HU sits far below the bone/soft-tissue midpoint, so a blur
/// pushes the surface outward and fuses neighbouring bones) and averages thin
/// plates below the threshold altogether. Relaxing the *mesh* removes the
/// voxel staircase without either effect: the paired steps cancel each
/// other's volume change to first order.
pub(super) fn taubin_smooth(mesh: &mut SurfaceMesh, iterations: u32) {
    use rayon::prelude::*;
    // λ + μ slightly negative puts the pass band at k ≈ 0.025: everything
    // above it decays, nothing below it grows by more than a rounding error.
    // A marching-tetrahedra mesh has several vertices per voxel, so the voxel
    // staircase is a *low* mesh frequency and needs this narrow a pass band.
    const LAMBDA: f32 = 0.63;
    const MU: f32 = -0.64;
    if iterations == 0 || mesh.vertices.is_empty() {
        return;
    }
    let n = mesh.vertices.len();

    // Vertex → neighbour adjacency in CSR form, so a step is a parallel
    // gather. Each triangle lists both other corners for each of its three,
    // which counts an edge shared by two triangles twice — uniformly, so the
    // umbrella average is unaffected.
    let mut start = vec![0u32; n + 1];
    for &vi in &mesh.indices {
        start[vi as usize + 1] += 2;
    }
    for i in 0..n {
        start[i + 1] += start[i];
    }
    let mut fill: Vec<u32> = start[..n].to_vec();
    let mut neighbours = vec![0u32; start[n] as usize];
    for tri in mesh.indices.chunks_exact(3) {
        for c in 0..3 {
            let slot = &mut fill[tri[c] as usize];
            neighbours[*slot as usize] = tri[(c + 1) % 3];
            neighbours[*slot as usize + 1] = tri[(c + 2) % 3];
            *slot += 2;
        }
    }

    let mut cur = std::mem::take(&mut mesh.vertices);
    let mut next = vec![[0.0f32; 3]; n];
    let step = |cur: &mut Vec<[f32; 3]>, next: &mut Vec<[f32; 3]>, factor: f32| {
        let src: &[[f32; 3]] = cur;
        next.par_iter_mut().enumerate().for_each(|(i, out)| {
            let ring = &neighbours[start[i] as usize..start[i + 1] as usize];
            let v = src[i];
            if ring.is_empty() {
                *out = v;
                return;
            }
            let mut sum = [0.0f32; 3];
            for &j in ring {
                let p = src[j as usize];
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
            }
            let inv = 1.0 / ring.len() as f32;
            *out = [
                v[0] + factor * (sum[0] * inv - v[0]),
                v[1] + factor * (sum[1] * inv - v[1]),
                v[2] + factor * (sum[2] * inv - v[2]),
            ];
        });
        std::mem::swap(cur, next);
    };
    for _ in 0..iterations {
        step(&mut cur, &mut next, LAMBDA);
        step(&mut cur, &mut next, MU);
    }
    mesh.vertices = cur;
    mesh.normals = vertex_normals(&mesh.vertices, &mesh.indices);
}

// NOTE: near-duplicate of `structure_mesh::emit_tet_triangles`, but that copy
// uses negative=inside for its SDF while this one is threshold-shifted HU with
// the sign flipped by the caller, and this one welds its output by grid edge —
// kept separate per the file-split instructions.
fn emit_tet_triangles(p: &[[f32; 3]; 4], s: &[f32; 4], ids: &[u32; 4], out: &mut SlabMesh) {
    // Negative = inside (matches structure_mesh convention after sign-flip above).
    let mask: u8 = (if s[0] < 0.0 { 1 } else { 0 })
        | (if s[1] < 0.0 { 2 } else { 0 })
        | (if s[2] < 0.0 { 4 } else { 0 })
        | (if s[3] < 0.0 { 8 } else { 0 });
    if mask == 0 || mask == 0b1111 {
        return;
    }

    // A crossing on the edge a–b: its position and the edge's identity. The
    // edge is walked from the lower node id so every tetrahedron sharing it
    // computes the bit-identical point.
    type EdgeVertex = ([f32; 3], u64);
    let interp = |a: usize, b: usize| -> EdgeVertex {
        let (a, b) = if ids[a] <= ids[b] { (a, b) } else { (b, a) };
        let sa = s[a];
        let sb = s[b];
        let denom = sa - sb;
        let t = if denom.abs() > 1e-8 { sa / denom } else { 0.5 };
        let t = t.clamp(0.0, 1.0);
        (
            [
                p[a][0] + t * (p[b][0] - p[a][0]),
                p[a][1] + t * (p[b][1] - p[a][1]),
                p[a][2] + t * (p[b][2] - p[a][2]),
            ],
            ((ids[a] as u64) << 32) | ids[b] as u64,
        )
    };

    let inside_corner = (0..4).find(|&i| s[i] < 0.0).unwrap_or(0);
    let inside_pos = p[inside_corner];

    let push_oriented = |va: EdgeVertex, vb: EdgeVertex, vc: EdgeVertex, out: &mut SlabMesh| {
        let (a, b, c) = (va.0, vb.0, vc.0);
        let nx = (b[1] - a[1]) * (c[2] - a[2]) - (b[2] - a[2]) * (c[1] - a[1]);
        let ny = (b[2] - a[2]) * (c[0] - a[0]) - (b[0] - a[0]) * (c[2] - a[2]);
        let nz = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        let cx = (a[0] + b[0] + c[0]) / 3.0 - inside_pos[0];
        let cy = (a[1] + b[1] + c[1]) / 3.0 - inside_pos[1];
        let cz = (a[2] + b[2] + c[2]) / 3.0 - inside_pos[2];
        let outward = nx * cx + ny * cy + nz * cz;
        let (vb, vc) = if outward >= 0.0 { (vb, vc) } else { (vc, vb) };
        for (pos, key) in [va, vb, vc] {
            let i = out.intern(key, pos);
            out.idx.push(i);
        }
    };
    let verts = out;

    match mask {
        0b0001 => push_oriented(interp(0, 1), interp(0, 2), interp(0, 3), verts),
        0b0010 => push_oriented(interp(1, 0), interp(1, 2), interp(1, 3), verts),
        0b0100 => push_oriented(interp(2, 0), interp(2, 1), interp(2, 3), verts),
        0b1000 => push_oriented(interp(3, 0), interp(3, 1), interp(3, 2), verts),
        0b1110 => push_oriented(interp(0, 1), interp(0, 2), interp(0, 3), verts),
        0b1101 => push_oriented(interp(1, 0), interp(1, 2), interp(1, 3), verts),
        0b1011 => push_oriented(interp(2, 0), interp(2, 1), interp(2, 3), verts),
        0b0111 => push_oriented(interp(3, 0), interp(3, 1), interp(3, 2), verts),
        0b0011 => {
            let q0 = interp(0, 2);
            let q1 = interp(1, 2);
            let q2 = interp(1, 3);
            let q3 = interp(0, 3);
            push_oriented(q0, q1, q2, verts);
            push_oriented(q0, q2, q3, verts);
        }
        0b0101 => {
            let q0 = interp(0, 1);
            let q1 = interp(2, 1);
            let q2 = interp(2, 3);
            let q3 = interp(0, 3);
            push_oriented(q0, q1, q2, verts);
            push_oriented(q0, q2, q3, verts);
        }
        0b1001 => {
            let q0 = interp(0, 1);
            let q1 = interp(0, 2);
            let q2 = interp(3, 2);
            let q3 = interp(3, 1);
            push_oriented(q0, q1, q2, verts);
            push_oriented(q0, q2, q3, verts);
        }
        0b0110 => {
            let q0 = interp(1, 0);
            let q1 = interp(2, 0);
            let q2 = interp(2, 3);
            let q3 = interp(1, 3);
            push_oriented(q0, q1, q2, verts);
            push_oriented(q0, q2, q3, verts);
        }
        0b1010 => {
            let q0 = interp(1, 0);
            let q1 = interp(1, 2);
            let q2 = interp(3, 2);
            let q3 = interp(3, 0);
            push_oriented(q0, q1, q2, verts);
            push_oriented(q0, q2, q3, verts);
        }
        0b1100 => {
            let q0 = interp(2, 0);
            let q1 = interp(2, 1);
            let q2 = interp(3, 1);
            let q3 = interp(3, 0);
            push_oriented(q0, q1, q2, verts);
            push_oriented(q0, q2, q3, verts);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const N: usize = 24;
    const CENTER: f32 = 11.3;
    const RADIUS: f32 = 7.1;
    const IDENTITY: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// `f(dist)` sampled on an N³ unit grid around `CENTER`.
    fn radial_field(f: impl Fn(f32) -> f32) -> Vec<f32> {
        let mut data = vec![0.0f32; N * N * N];
        for k in 0..N {
            for j in 0..N {
                for i in 0..N {
                    let d = ((i as f32 - CENTER).powi(2)
                        + (j as f32 - CENTER).powi(2)
                        + (k as f32 - CENTER).powi(2))
                    .sqrt();
                    data[k * N * N + j * N + i] = f(d);
                }
            }
        }
        data
    }

    fn mesh_of(data: &[f32]) -> SurfaceMesh {
        extract_iso_mesh(data, [N; 3], [1.0; 3], [0.0; 3], IDENTITY, 0.0).expect("surface")
    }

    fn radii(mesh: &SurfaceMesh) -> (f32, f32) {
        let r: Vec<f32> = mesh
            .vertices
            .iter()
            .map(|v| v.iter().map(|c| (c - CENTER).powi(2)).sum::<f32>().sqrt())
            .collect();
        let mean = r.iter().sum::<f32>() / r.len() as f32;
        let var = r.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / r.len() as f32;
        (mean, var.sqrt())
    }

    /// The mesher must hand back one connected surface, not triangle soup:
    /// every edge of a closed surface is shared by exactly two triangles. This
    /// is what smooth shading and `taubin_smooth` both depend on.
    #[test]
    fn iso_mesh_is_welded_and_closed() {
        let mesh = mesh_of(&radial_field(|d| RADIUS - d));
        assert!(
            mesh.vertices.len() * 3 < mesh.indices.len(),
            "vertices are not shared: {} vertices for {} indices",
            mesh.vertices.len(),
            mesh.indices.len()
        );
        let mut edges: HashMap<(u32, u32), u32> = HashMap::new();
        for tri in mesh.indices.chunks_exact(3) {
            for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
                *edges.entry((a.min(b), a.max(b))).or_default() += 1;
            }
        }
        let open = edges.values().filter(|&&n| n != 2).count();
        assert_eq!(
            open,
            0,
            "{open} of {} edges are not shared by two triangles",
            edges.len()
        );
    }

    /// Winding and normals point away from the inside (above-threshold) region.
    #[test]
    fn iso_mesh_normals_point_outward() {
        let mesh = mesh_of(&radial_field(|d| RADIUS - d));
        for (v, n) in mesh.vertices.iter().zip(&mesh.normals) {
            let out = [v[0] - CENTER, v[1] - CENTER, v[2] - CENTER];
            assert!(dot(out, *n) > 0.0, "inward normal {n:?} at {v:?}");
        }
    }

    /// Taubin smoothing takes the staircase out of a binary (voxel-edged)
    /// sphere without shrinking it — the property that makes it safe for bone,
    /// where a field blur is not.
    #[test]
    fn taubin_smooths_without_shrinking() {
        let mut mesh = mesh_of(&radial_field(|d| if d < RADIUS { 1.0 } else { -1.0 }));
        let (mean_before, rough_before) = radii(&mesh);
        taubin_smooth(&mut mesh, 30);
        let (mean_after, rough_after) = radii(&mesh);
        assert!(
            rough_after < rough_before * 0.55,
            "roughness {rough_before} -> {rough_after}"
        );
        assert!(
            (mean_after - mean_before).abs() < 0.01 * mean_before,
            "mean radius moved {mean_before} -> {mean_after}"
        );
    }
}
