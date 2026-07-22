// ── Marching tetrahedra ──────────────────────────────────────────────────────

use rayon::prelude::*;

use super::types::SignedDistanceField;

/// Extract an iso-surface mesh at SDF = 0.
pub(super) fn marching_tetrahedra(sdf: &SignedDistanceField) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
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
