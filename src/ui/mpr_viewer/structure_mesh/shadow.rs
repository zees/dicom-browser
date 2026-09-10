// ── Beam's-eye shadow of a structure ─────────────────────────────────────────
//
// The outline a structure casts on the beam's isocenter plane: not a slice
// through the plane (that is `intersect_mesh_with_oblique_plane`) but the whole
// projected extent, which is what an MLC aperture is judged against.
//
// The shadow is found by rasterizing the *projected surface* into an occupancy
// grid and tracing its 0.5 iso-line with marching squares, rather than by
// collecting silhouette edges off the mesh. A closed surface's silhouette edges
// include every fold the surface makes towards the viewer, so a lung or a
// rectum would come back with a tangle of interior curves that read as extra
// ROIs. The rasterized union is exactly the shadow and nothing else.

use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

use super::types::StructureMesh;

/// Target grid pitch, in isocenter-plane mm. Mesh triangles are voxel-sized
/// (~1 mm), so a finer grid buys nothing the surface can resolve.
const CELL_MM: f32 = 1.0;
/// Cap on either grid axis; a body-sized ROI at 1 mm stays well inside it, and
/// a stray huge one coarsens instead of allocating without bound.
const MAX_CELLS: usize = 512;

/// Project `mesh` onto the plane through `iso` spanned by `right`/`up` and
/// return the outline of its shadow as 2D segments in that plane's mm
/// coordinates, measured from `iso`.
///
/// `beam_dir` points from the source towards the isocenter. `sad_mm` is the
/// source-axis distance: with it the projection diverges from the source the
/// way the beam does, so the shadow is drawn at the same isocenter scale as the
/// leaves and jaws. `None` (a plan that states no SAD) falls back to a parallel
/// projection along `beam_dir`, which is the same picture for anything close to
/// the isocenter plane and understates the magnification of anything far from
/// it.
///
/// `cancelled` is polled as the work proceeds — per chunk of triangles, which on
/// a body-sized ROI is a few milliseconds apart — and returns `None` as soon as
/// it is set. A shadow whose beam geometry is already out of date is pure waste,
/// and finishing it would keep the pool from the job that replaced it.
pub(in crate::ui::mpr_viewer) fn beam_shadow_outline(
    mesh: &StructureMesh,
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    beam_dir: [f32; 3],
    sad_mm: Option<f32>,
    cancelled: &AtomicBool,
) -> Option<Vec<([f32; 2], [f32; 2])>> {
    if mesh.triangles.is_empty() || mesh.vertices.is_empty() {
        return Some(Vec::new());
    }

    let proj = Projector {
        iso,
        right,
        up,
        beam_dir,
        // A SAD that is not a positive, finite length says nothing usable; fall
        // back to a parallel projection rather than dividing by it.
        sad: sad_mm.filter(|s| s.is_finite() && *s > 1.0),
    };
    let Some(grid) = Grid::covering_mesh(mesh, &proj) else {
        return Some(Vec::new());
    };

    // The surface is walked once, projecting each triangle's own vertices — the
    // meshes carry an unshared vertex per corner, so a projected-vertex table
    // would be three times the triangle count in memory and no fewer multiplies.
    //
    // Rasterizing is the expensive half by a wide margin (projection is well
    // under a fifth of it), so the triangles are split across the pool and each
    // chunk marks its own grid. Merging them is a bitwise OR, which is why the
    // result does not depend on how the work was divided.
    let (occ, drawn) = rasterize(mesh, &grid, &proj, true, cancelled);
    // A mesh whose winding is not consistent has no two sheets to choose
    // between, and the half that was kept would be full of holes. Rasterizing
    // everything is twice the work and always right, so it is what an
    // unexpectedly thin sheet falls back to.
    let occ = if drawn * 8 < mesh.triangles.len() {
        rasterize(mesh, &grid, &proj, false, cancelled).0
    } else {
        occ
    };
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }

    Some(marching_squares(&occ, &grid))
}

/// Mark every grid cell the mesh's projected triangles cover, returning the
/// occupancy and how many triangles were rasterized.
///
/// `near_sheet_only` keeps just the triangles that face the source. Every ray
/// that meets a closed surface enters it exactly once, so that sheet already
/// covers the whole shadow and the one behind it is duplicated work. Which sign
/// is the near sheet depends on the mesh's winding convention, and it does not
/// matter: either sheet projects onto the same shadow.
fn rasterize(
    mesh: &StructureMesh,
    grid: &Grid,
    proj: &Projector,
    near_sheet_only: bool,
    cancelled: &AtomicBool,
) -> (Vec<bool>, usize) {
    /// Triangles per parallel chunk. Large enough that a chunk is worth a task
    /// and the per-chunk grids stay few, small enough to keep every core busy on
    /// a mesh of any size.
    const CHUNK: usize = 65_536;

    mesh.triangles
        .par_chunks(CHUNK)
        .map(|chunk| {
            let mut occ = vec![false; grid.nx * grid.ny];
            let mut drawn = 0usize;
            if cancelled.load(Ordering::Relaxed) {
                return (occ, drawn);
            }
            for tri in chunk {
                let (Some(a), Some(b), Some(c)) = (
                    proj.project(mesh.vertices[tri[0] as usize]),
                    proj.project(mesh.vertices[tri[1] as usize]),
                    proj.project(mesh.vertices[tri[2] as usize]),
                ) else {
                    continue;
                };
                if near_sheet_only && edge(a, b, c) <= 0.0 {
                    continue;
                }
                drawn += 1;
                grid.fill_triangle(&mut occ, a, b, c);
            }
            (occ, drawn)
        })
        .reduce(
            || (vec![false; grid.nx * grid.ny], 0),
            |(mut acc, acc_drawn), (part, part_drawn)| {
                for (a, b) in acc.iter_mut().zip(part) {
                    *a |= b;
                }
                (acc, acc_drawn + part_drawn)
            },
        )
}

/// The beam's projection onto its isocenter plane.
struct Projector {
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    beam_dir: [f32; 3],
    /// Source-axis distance; `None` projects in parallel along `beam_dir`.
    sad: Option<f32>,
}

impl Projector {
    /// One point in isocenter-plane mm, or `None` where the projection is
    /// undefined — a point at or behind the source plane. Real anatomy never
    /// gets there (the source sits a metre out), but a plan with a nonsense SAD
    /// must not produce infinities that swallow the grid.
    fn project(&self, v: [f32; 3]) -> Option<[f32; 2]> {
        let d = [v[0] - self.iso[0], v[1] - self.iso[1], v[2] - self.iso[2]];
        let u = d[0] * self.right[0] + d[1] * self.right[1] + d[2] * self.right[2];
        let w = d[0] * self.up[0] + d[1] * self.up[1] + d[2] * self.up[2];
        match self.sad {
            // Distance from the source along the beam axis; the shadow on the
            // isocenter plane scales by sad / that distance.
            Some(sad) => {
                let t = d[0] * self.beam_dir[0] + d[1] * self.beam_dir[1] + d[2] * self.beam_dir[2];
                let from_source = sad + t;
                (from_source > 1.0).then(|| {
                    let m = sad / from_source;
                    [u * m, w * m]
                })
            }
            None => Some([u, w]),
        }
    }
}

/// The rasterization lattice: cell `(i, j)` samples the plane at its centre.
struct Grid {
    min: [f32; 2],
    cell: [f32; 2],
    /// `1 / cell`, kept because locating a cell is the innermost operation of
    /// the whole rasterization and a divide there costs more than the projection
    /// that produced the point.
    inv_cell: [f32; 2],
    nx: usize,
    ny: usize,
}

impl Grid {
    /// A grid covering the mesh's whole shadow with one cell of padding, so the
    /// traced outline always closes inside the grid instead of running off it.
    ///
    /// Bounded from the eight corners of the mesh's AABB rather than from every
    /// vertex: the projection is projective, so it maps the box to the convex
    /// hull of the projected corners and nothing inside the box can land
    /// outside it. A corner that projects nowhere (behind the source) leaves the
    /// bound undefined, and the shadow is abandoned rather than guessed at.
    fn covering_mesh(mesh: &StructureMesh, proj: &Projector) -> Option<Self> {
        let (lo, hi) = mesh.aabb();
        let (mut min_u, mut min_v) = (f32::INFINITY, f32::INFINITY);
        let (mut max_u, mut max_v) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for ix in 0..2 {
            for iy in 0..2 {
                for iz in 0..2 {
                    let corner = [
                        if ix == 0 { lo[0] } else { hi[0] },
                        if iy == 0 { lo[1] } else { hi[1] },
                        if iz == 0 { lo[2] } else { hi[2] },
                    ];
                    let p = proj.project(corner)?;
                    min_u = min_u.min(p[0]);
                    min_v = min_v.min(p[1]);
                    max_u = max_u.max(p[0]);
                    max_v = max_v.max(p[1]);
                }
            }
        }
        if !min_u.is_finite() || !min_v.is_finite() || !max_u.is_finite() || !max_v.is_finite() {
            return None;
        }
        let span_u = (max_u - min_u).max(CELL_MM);
        let span_v = (max_v - min_v).max(CELL_MM);
        let nx = ((span_u / CELL_MM).ceil() as usize).clamp(1, MAX_CELLS) + 2;
        let ny = ((span_v / CELL_MM).ceil() as usize).clamp(1, MAX_CELLS) + 2;
        let cell = [span_u / (nx - 2) as f32, span_v / (ny - 2) as f32];
        Some(Self {
            min: [min_u - cell[0], min_v - cell[1]],
            cell,
            inv_cell: [1.0 / cell[0], 1.0 / cell[1]],
            nx,
            ny,
        })
    }

    /// Centre of cell `(i, j)` in plane mm.
    fn centre(&self, i: usize, j: usize) -> [f32; 2] {
        [
            self.min[0] + (i as f32 + 0.5) * self.cell[0],
            self.min[1] + (j as f32 + 0.5) * self.cell[1],
        ]
    }

    fn cell_of(&self, p: [f32; 2]) -> (isize, isize) {
        (
            ((p[0] - self.min[0]) * self.inv_cell[0]).floor() as isize,
            ((p[1] - self.min[1]) * self.inv_cell[1]).floor() as isize,
        )
    }

    fn mark(&self, occ: &mut [bool], i: isize, j: isize) {
        if i >= 0 && j >= 0 && (i as usize) < self.nx && (j as usize) < self.ny {
            occ[j as usize * self.nx + i as usize] = true;
        }
    }

    /// Mark every cell the projected triangle covers.
    ///
    /// A reconstructed surface's triangles are about the size of a voxel, so
    /// nearly all of them land inside a cell or two: for those the three corner
    /// cells *are* the coverage, and scan-converting them would cost more than
    /// it adds. Only the rare triangle that spans the grid is scan-converted,
    /// with its edges walked as well so a long thin one cannot slip between
    /// cell centres.
    fn fill_triangle(&self, occ: &mut [bool], a: [f32; 2], b: [f32; 2], c: [f32; 2]) {
        // The corners' cells come first and the bounding box is derived from
        // them, so the common case locates three cells and no more.
        let corners = [self.cell_of(a), self.cell_of(b), self.cell_of(c)];
        let i0 = corners[0].0.min(corners[1].0).min(corners[2].0);
        let i1 = corners[0].0.max(corners[1].0).max(corners[2].0);
        let j0 = corners[0].1.min(corners[1].1).min(corners[2].1);
        let j1 = corners[0].1.max(corners[1].1).max(corners[2].1);
        if i1 - i0 <= 1 && j1 - j0 <= 1 {
            for (i, j) in corners {
                self.mark(occ, i, j);
            }
            return;
        }
        let area = edge(a, b, c);
        if area.abs() > f32::EPSILON {
            let sign = area.signum();
            for j in j0.max(0)..=j1.min(self.ny as isize - 1) {
                for i in i0.max(0)..=i1.min(self.nx as isize - 1) {
                    let p = self.centre(i as usize, j as usize);
                    if edge(a, b, p) * sign >= 0.0
                        && edge(b, c, p) * sign >= 0.0
                        && edge(c, a, p) * sign >= 0.0
                    {
                        occ[j as usize * self.nx + i as usize] = true;
                    }
                }
            }
        }
        for (p, q) in [(a, b), (b, c), (c, a)] {
            self.mark_line(occ, p, q);
        }
    }

    /// Mark the cells a segment passes through (a plain DDA walk).
    fn mark_line(&self, occ: &mut [bool], p: [f32; 2], q: [f32; 2]) {
        let (pi, pj) = self.cell_of(p);
        let (qi, qj) = self.cell_of(q);
        let steps = (qi - pi).abs().max((qj - pj).abs()).max(1) as usize;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let i = pi as f32 + (qi - pi) as f32 * t;
            let j = pj as f32 + (qj - pj) as f32 * t;
            self.mark(occ, i.round() as isize, j.round() as isize);
        }
    }
}

/// Twice the signed area of the triangle `(a, b, p)`.
fn edge(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// Trace the boundary of the occupancy grid as line segments in plane mm.
///
/// The occupancy is first smoothed to a 0…1 field by a 3×3 box blur and the
/// 0.5 iso-line is then interpolated, which turns what would be a staircase of
/// cell edges into an outline that reads as a contour at any zoom.
///
/// The blur is also what closes pinholes: a solid shadow can keep a stray
/// unfilled cell where thin triangles meet, and left alone each one would trace
/// its own little loop and the ROI would look perforated. Such a cell blurs to
/// at least 5/9, which is above the level, so it never becomes a hole.
fn marching_squares(occ: &[bool], grid: &Grid) -> Vec<([f32; 2], [f32; 2])> {
    let (nx, ny) = (grid.nx, grid.ny);
    if nx < 2 || ny < 2 {
        return Vec::new();
    }
    let at = |i: isize, j: isize| -> f32 {
        if i < 0 || j < 0 || i as usize >= nx || j as usize >= ny {
            0.0
        } else if occ[j as usize * nx + i as usize] {
            1.0
        } else {
            0.0
        }
    };
    let smooth = |i: usize, j: usize| -> f32 {
        let mut sum = 0.0;
        for dj in -1..=1 {
            for di in -1..=1 {
                sum += at(i as isize + di, j as isize + dj);
            }
        }
        sum / 9.0
    };
    // Both passes run over the pool: on a body-sized ROI the grid is a quarter
    // of a million cells, and tracing it serially costs as much as projecting
    // the mesh did.
    let field: Vec<f32> = (0..ny)
        .into_par_iter()
        .flat_map_iter(|j| (0..nx).map(move |i| (i, j)))
        .map(|(i, j)| smooth(i, j))
        .collect();

    const LEVEL: f32 = 0.5;
    (0..ny - 1)
        .into_par_iter()
        .flat_map_iter(|j| {
            let field = &field;
            (0..nx - 1).flat_map(move |i| {
                let v00 = field[j * nx + i];
                let v10 = field[j * nx + i + 1];
                let v11 = field[(j + 1) * nx + i + 1];
                let v01 = field[(j + 1) * nx + i];
                let bits = (v00 >= LEVEL) as u8
                    | ((v10 >= LEVEL) as u8) << 1
                    | ((v11 >= LEVEL) as u8) << 2
                    | ((v01 >= LEVEL) as u8) << 3;
                let mut out: [Option<([f32; 2], [f32; 2])>; 2] = [None, None];
                if bits != 0 && bits != 15 {
                    let p00 = grid.centre(i, j);
                    let p10 = grid.centre(i + 1, j);
                    let p11 = grid.centre(i + 1, j + 1);
                    let p01 = grid.centre(i, j + 1);
                    let bottom = lerp_edge(p00, v00, p10, v10);
                    let rightside = lerp_edge(p10, v10, p11, v11);
                    let top = lerp_edge(p01, v01, p11, v11);
                    let leftside = lerp_edge(p00, v00, p01, v01);
                    // The two saddle cases (5, 10) are resolved one way without
                    // consulting the cell average: at this scale either
                    // resolution draws the same outline to within a cell.
                    match bits {
                        1 | 14 => out[0] = Some((leftside, bottom)),
                        2 | 13 => out[0] = Some((bottom, rightside)),
                        3 | 12 => out[0] = Some((leftside, rightside)),
                        4 | 11 => out[0] = Some((rightside, top)),
                        6 | 9 => out[0] = Some((bottom, top)),
                        7 | 8 => out[0] = Some((leftside, top)),
                        5 => out = [Some((leftside, bottom)), Some((rightside, top))],
                        10 => out = [Some((bottom, rightside)), Some((leftside, top))],
                        _ => {}
                    }
                }
                out.into_iter().flatten()
            })
        })
        .collect()
}

/// Where the 0.5 level crosses the edge from `a` to `b`.
fn lerp_edge(a: [f32; 2], va: f32, b: [f32; 2], vb: f32) -> [f32; 2] {
    let d = vb - va;
    let t = if d.abs() < 1e-6 {
        0.5
    } else {
        ((0.5 - va) / d).clamp(0.0, 1.0)
    };
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

#[cfg(test)]
mod tests {
    use super::super::synthetic_sphere_mesh;
    use super::*;

    /// CT-like grid the fixture meshes are reconstructed on: (dz, dy, dx).
    const SPACING: (f32, f32, f32) = (2.0, 1.0, 1.0);

    /// A flag nothing ever sets: the tests never cancel their own work.
    fn live() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// Extreme of the traced outline along each axis.
    fn bounds(segs: &[([f32; 2], [f32; 2])]) -> ([f32; 2], [f32; 2]) {
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for (a, b) in segs {
            for p in [a, b] {
                for k in 0..2 {
                    min[k] = min[k].min(p[k]);
                    max[k] = max[k].max(p[k]);
                }
            }
        }
        (min, max)
    }

    #[test]
    fn a_sphere_at_the_isocenter_casts_a_shadow_of_its_own_radius() {
        let mesh = synthetic_sphere_mesh([0.0, 0.0, 0.0], 30.0, SPACING, 24, 48);
        let segs = beam_shadow_outline(
            &mesh,
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0],
            Some(1000.0),
            &live(),
        )
        .expect("not cancelled");
        assert!(!segs.is_empty(), "a sphere must cast a shadow");
        let (min, max) = bounds(&segs);
        for k in 0..2 {
            assert!(
                (min[k] + 30.0).abs() < 3.0 && (max[k] - 30.0).abs() < 3.0,
                "axis {k}: {min:?}..{max:?} is not a 30 mm disc"
            );
        }
        // Every traced point sits on the rim. Only the near sheet of the surface
        // is rasterized, so a winding convention read the wrong way — or a
        // rasterizer that leaves holes — would show up here as outline inside
        // the disc, and the shadow would be drawn perforated.
        for (a, b) in &segs {
            for p in [a, b] {
                let r = (p[0] * p[0] + p[1] * p[1]).sqrt();
                assert!(
                    (r - 30.0).abs() < 3.0,
                    "outline point {p:?} is {r} mm out, not on the 30 mm rim"
                );
            }
        }
    }

    #[test]
    fn the_whole_extent_casts_the_shadow_not_just_the_isocenter_slice() {
        // A sphere pushed 25 mm off the plane along the beam axis is not cut by
        // the isocenter plane at all, yet it still shadows it.
        let mesh = synthetic_sphere_mesh([0.0, 25.0, 0.0], 20.0, SPACING, 24, 48);
        let segs = beam_shadow_outline(
            &mesh,
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0],
            Some(1000.0),
            &live(),
        )
        .expect("not cancelled");
        let (min, max) = bounds(&segs);
        assert!(
            (max[0] - min[0]) > 30.0,
            "off-plane sphere lost its shadow: {min:?}..{max:?}"
        );
    }

    #[test]
    fn a_sphere_beyond_the_isocenter_is_magnified_by_the_divergence() {
        // 200 mm past the isocenter at SAD 1000: the shadow grows by 1000/1200.
        let mesh = synthetic_sphere_mesh([0.0, 200.0, 0.0], 20.0, SPACING, 24, 48);
        let dir = [0.0, 1.0, 0.0];
        let near = beam_shadow_outline(
            &mesh,
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            dir,
            None,
            &live(),
        )
        .expect("not cancelled");
        let diverged = beam_shadow_outline(
            &mesh,
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            dir,
            Some(1000.0),
            &live(),
        )
        .expect("not cancelled");
        let (pmin, pmax) = bounds(&near);
        let (dmin, dmax) = bounds(&diverged);
        let parallel_width = pmax[0] - pmin[0];
        let diverged_width = dmax[0] - dmin[0];
        assert!(
            diverged_width < parallel_width,
            "beyond the isocenter the shadow must shrink: {diverged_width} vs {parallel_width}"
        );
        let expected = parallel_width * 1000.0 / 1200.0;
        assert!(
            (diverged_width - expected).abs() < 3.0,
            "expected ~{expected}, got {diverged_width}"
        );
    }
}
