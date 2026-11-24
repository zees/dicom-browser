//! Contours → pixels on the image grid (plan-75 §2.3, §2.4, §3.2).
//!
//! Each closed contour is assigned to one slice: the image it references
//! when it lies on that image's plane, else the nearest image within the
//! tolerance, else it is dropped. A pixel is set when its centre lies inside
//! the even-odd union of the slice's contours: the parity rule of
//! `phantom::contour::inside` and the mesh code's `crossing_parity`, run as
//! a scanline (one ray per pixel row, sorted crossings).

use std::collections::HashMap;

use crate::model::structures::ContourGeometricType;

use super::grid::{ImageGrid, dot, normalize, sub};

/// A contour must be this parallel to the slices (|cos| of the normals):
/// the mesh code's `NEAR_AXIAL_DOT`, about 2.6°.
pub(crate) const PARALLEL_DOT: f64 = 0.999;

/// One contour of an ROI, in patient mm.
pub(crate) struct SourceContour {
    pub kind: ContourGeometricType,
    /// Referenced SOP Instance UID; empty when the contour names no image.
    pub ref_sop: String,
    pub points: Vec<[f64; 3]>,
}

/// What became of an ROI's contours.
#[derive(Default, Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct ContourStats {
    pub total: usize,
    /// Placed on a slice.
    pub used: usize,
    /// `POINT` contours (or a single point).
    pub point: usize,
    /// `OPEN_PLANAR` / `OPEN_NONPLANAR`.
    pub open: usize,
    /// Fewer than three distinct points or no area.
    pub degenerate: usize,
    /// Not parallel to the slices.
    pub tilted: usize,
    /// No image within the tolerance.
    pub dropped: usize,
    /// The largest distance of a dropped contour to its nearest image, mm.
    pub worst_dropped_mm: Option<f64>,
    /// Placed, but a slice whose contours set no pixel centre (thinner than
    /// a pixel).
    pub empty_slices: usize,
}

/// An ROI's pixels on the grid: a box (`[column, row, slice]`), occupancy
/// column fastest, then row, then slice — the shape the SEG writer takes.
pub(crate) struct RoiRaster {
    pub min: [usize; 3],
    pub dims: [usize; 3],
    pub occupancy: Vec<bool>,
    /// Slices with at least one pixel: the SEG frames of this segment.
    pub frames: usize,
    pub pixels: usize,
}

/// Fill one ROI's contours into the grid. `sop_index` maps an image's SOP
/// Instance UID to its slice. `None` when no pixel is set.
pub(crate) fn rasterize(
    grid: &ImageGrid,
    contours: &[SourceContour],
    tolerance_mm: f64,
    sop_index: &HashMap<&str, usize>,
) -> (Option<RoiRaster>, ContourStats) {
    let mut stats = ContourStats {
        total: contours.len(),
        ..Default::default()
    };
    let mut per_slice: HashMap<usize, Vec<Vec<[f64; 2]>>> = HashMap::new();
    for c in contours {
        match c.kind {
            ContourGeometricType::Point => {
                stats.point += 1;
                continue;
            }
            ContourGeometricType::OpenPlanar | ContourGeometricType::OpenNonplanar => {
                stats.open += 1;
                continue;
            }
            ContourGeometricType::ClosedPlanar | ContourGeometricType::ClosedPlanarXor => {}
        }
        if c.points.len() == 1 {
            stats.point += 1;
            continue;
        }
        let Some(normal) = (c.points.len() >= 3)
            .then(|| newell_normal(&c.points))
            .flatten()
        else {
            stats.degenerate += 1;
            continue;
        };
        if dot(normal, grid.normal).abs() < PARALLEL_DOT {
            stats.tilted += 1;
            continue;
        }
        match assign(grid, c, tolerance_mm, sop_index) {
            Ok(k) => {
                stats.used += 1;
                let poly = c.points.iter().map(|p| grid.to_pixel(k, *p)).collect();
                per_slice.entry(k).or_default().push(poly);
            }
            Err(distance) => {
                stats.dropped += 1;
                stats.worst_dropped_mm = Some(stats.worst_dropped_mm.unwrap_or(0.0).max(distance));
            }
        }
    }

    // Spans (slice, row, first column, end column), per slice.
    let mut spans: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut slices: Vec<usize> = per_slice.keys().copied().collect();
    slices.sort_unstable();
    for k in slices {
        let before = spans.len();
        fill(&per_slice[&k], grid.rows, grid.cols, |j, i0, i1| {
            spans.push((k, j, i0, i1))
        });
        if spans.len() == before {
            stats.empty_slices += 1;
        }
    }
    if spans.is_empty() {
        return (None, stats);
    }

    let mut lo = [usize::MAX; 3];
    let mut hi = [0usize; 3];
    for &(k, j, i0, i1) in &spans {
        lo = [lo[0].min(i0), lo[1].min(j), lo[2].min(k)];
        hi = [hi[0].max(i1), hi[1].max(j + 1), hi[2].max(k + 1)];
    }
    let dims = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    let mut occupancy = vec![false; dims[0] * dims[1] * dims[2]];
    let mut pixels = 0;
    let mut frames = 0;
    let mut last_k = usize::MAX;
    for &(k, j, i0, i1) in &spans {
        if k != last_k {
            frames += 1;
            last_k = k;
        }
        let row = ((k - lo[2]) * dims[1] + (j - lo[1])) * dims[0];
        for i in i0..i1 {
            let cell = &mut occupancy[row + i - lo[0]];
            // Spans of one row never overlap; counted once regardless.
            if !*cell {
                *cell = true;
                pixels += 1;
            }
        }
    }
    (
        Some(RoiRaster {
            min: lo,
            dims,
            occupancy,
            frames,
            pixels,
        }),
        stats,
    )
}

/// The slice a closed contour belongs to (§2.4), or the distance to the
/// nearest image when none is within `tolerance_mm`.
fn assign(
    grid: &ImageGrid,
    c: &SourceContour,
    tolerance_mm: f64,
    sop_index: &HashMap<&str, usize>,
) -> Result<usize, f64> {
    let n = c.points.len() as f64;
    let mean = c.points.iter().fold([0.0; 3], |a, p| {
        [a[0] + p[0] / n, a[1] + p[1] / n, a[2] + p[2] / n]
    });
    let distance = |k: usize| dot(sub(mean, grid.slices[k].ipp), grid.normal).abs();
    if let Some(&k) = sop_index.get(c.ref_sop.as_str())
        && distance(k) <= tolerance_mm
    {
        return Ok(k);
    }
    let k = grid.nearest_slice(dot(mean, grid.normal));
    let d = distance(k);
    if d <= tolerance_mm { Ok(k) } else { Err(d) }
}

/// Newell's normal of a polygon, unit length; `None` when it has no area.
fn newell_normal(points: &[[f64; 3]]) -> Option<[f64; 3]> {
    let mut n = [0.0; 3];
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    let len = dot(n, n).sqrt();
    let scale = points
        .iter()
        .flat_map(|p| p.iter())
        .fold(0.0f64, |m, v| m.max(v.abs()))
        .max(1.0);
    // No area relative to the coordinates' size: collinear or repeated.
    if len <= 1e-9 * scale * scale {
        return None;
    }
    normalize(n)
}

/// Even-odd scanline fill of `polys` (pixel coordinates, `[column, row]`)
/// over a `rows × cols` image: calls `span(row, first, end)` for each run
/// of set pixels, in row order.
///
/// Pixel `(i, j)` is set when an odd number of edges crosses the ray from
/// its centre towards +x — the half-open rule `(a.y > y) != (b.y > y)`,
/// `x < x_cross` — i.e. for `i` in `[c₀, c₁)`, `[c₂, c₃)`, … of the sorted
/// crossings.
pub(crate) fn fill(
    polys: &[Vec<[f64; 2]>],
    rows: usize,
    cols: usize,
    mut span: impl FnMut(usize, usize, usize),
) {
    let (mut y_lo, mut y_hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in polys.iter().flatten() {
        y_lo = y_lo.min(p[1]);
        y_hi = y_hi.max(p[1]);
    }
    if !(y_lo.is_finite() && y_hi.is_finite()) || rows == 0 || cols == 0 {
        return;
    }
    let j0 = y_lo.ceil().max(0.0) as usize;
    let j1 = (y_hi.floor().min((rows - 1) as f64)).max(-1.0);
    if j1 < 0.0 {
        return;
    }
    let mut xs: Vec<f64> = Vec::new();
    for j in j0..=j1 as usize {
        let y = j as f64;
        xs.clear();
        for poly in polys {
            let n = poly.len();
            for e in 0..n {
                let (a, b) = (poly[e], poly[(e + 1) % n]);
                if (a[1] > y) != (b[1] > y) {
                    let t = (y - a[1]) / (b[1] - a[1]);
                    xs.push(a[0] + t * (b[0] - a[0]));
                }
            }
        }
        xs.sort_by(f64::total_cmp);
        for pair in xs.chunks_exact(2) {
            let first = pair[0].ceil().max(0.0);
            let end = pair[1].ceil().min(cols as f64);
            if end > first {
                span(j, first as usize, end as usize);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::rtstruct_to_seg::grid::ImageGrid;
    use crate::app::rtstruct_to_seg::grid::tests::axial_stack;

    fn mask(polys: &[Vec<[f64; 2]>], size: usize) -> Vec<Vec<bool>> {
        let mut m = vec![vec![false; size]; size];
        fill(polys, size, size, |j, i0, i1| m[j][i0..i1].fill(true));
        m
    }

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }

    fn count(m: &[Vec<bool>]) -> usize {
        m.iter().flatten().filter(|v| **v).count()
    }

    /// The scanline agrees with the per-pixel even-odd test.
    fn agrees_with_inside(polys: &[Vec<[f64; 2]>], size: usize) {
        let m = mask(polys, size);
        for (j, row) in m.iter().enumerate() {
            for (i, v) in row.iter().enumerate() {
                assert_eq!(
                    *v,
                    phantom::contour::inside(polys, i as f64, j as f64),
                    "pixel {i},{j}"
                );
            }
        }
    }

    #[test]
    fn a_square_sets_the_centres_inside() {
        let m = mask(&[square(1.5, 1.5, 4.5, 3.5)], 8);
        assert_eq!(count(&m), 6);
        assert!(m[2][2] && m[3][4] && !m[1][2] && !m[2][5]);
        agrees_with_inside(&[square(1.5, 1.5, 4.5, 3.5)], 8);
    }

    #[test]
    fn a_donut_has_an_empty_hole_and_an_island_in_it_is_set() {
        let outer = square(0.5, 0.5, 8.5, 8.5);
        let hole = square(2.5, 2.5, 6.5, 6.5);
        let island = square(3.5, 3.5, 5.5, 5.5);
        let m = mask(&[outer.clone(), hole.clone()], 10);
        assert_eq!(count(&m), 64 - 16);
        assert!(!m[4][4]);
        let m = mask(&[outer.clone(), hole.clone(), island.clone()], 10);
        assert_eq!(count(&m), 64 - 16 + 4);
        assert!(m[4][4]);
        agrees_with_inside(&[outer, hole, island], 10);
    }

    #[test]
    fn two_islands_and_a_triangle_match_the_parity_rule() {
        let polys = vec![
            square(0.5, 0.5, 2.5, 2.5),
            square(5.2, 4.1, 8.7, 9.9),
            vec![[1.0, 4.0], [4.0, 9.0], [0.0, 9.5]],
        ];
        agrees_with_inside(&polys, 11);
    }

    #[test]
    fn edge_exact_points_follow_the_half_open_rule() {
        // Edges through pixel centres: left/top edges in, right/bottom out.
        let polys = vec![square(1.0, 1.0, 3.0, 3.0)];
        let m = mask(&polys, 5);
        assert_eq!(count(&m), 4);
        assert!(m[1][1] && m[2][2] && !m[3][3] && !m[1][3]);
        agrees_with_inside(&polys, 5);
    }

    #[test]
    fn a_sub_pixel_sliver_sets_nothing() {
        let m = mask(&[square(2.1, 2.1, 2.9, 6.9)], 8);
        assert_eq!(count(&m), 0);
    }

    #[test]
    fn contours_outside_the_image_are_clipped() {
        let m = mask(&[square(-5.0, -5.0, 2.5, 20.0)], 6);
        assert_eq!(count(&m), 3 * 6);
    }

    fn contour(z: f64, sop: &str, kind: ContourGeometricType) -> SourceContour {
        SourceContour {
            kind,
            ref_sop: sop.to_owned(),
            points: vec![[1.5, 1.5, z], [4.5, 1.5, z], [4.5, 3.5, z], [1.5, 3.5, z]],
        }
    }

    fn run(
        grid: &ImageGrid,
        contours: &[SourceContour],
        tol: f64,
    ) -> (Option<RoiRaster>, ContourStats) {
        let index: HashMap<&str, usize> = grid
            .slices
            .iter()
            .enumerate()
            .map(|(k, s)| (s.sop_instance_uid.as_str(), k))
            .collect();
        rasterize(grid, contours, tol, &index)
    }

    #[test]
    fn slice_assignment_by_reference_by_distance_and_dropped() {
        // Slices at z = 0, 2, 4, 6, 8; SOP 1.2.3.(100 + k).
        let grid = ImageGrid::from_headers(&axial_stack(5, 2.0, 8)).unwrap();
        let closed = ContourGeometricType::ClosedPlanar;

        // By reference (z = 4 → slice 2).
        let (r, s) = run(&grid, &[contour(4.0, "1.2.3.102", closed)], 1.0);
        let r = r.unwrap();
        assert_eq!((r.min[2], r.dims[2], r.frames, r.pixels), (2, 1, 1, 6));
        assert_eq!(s.used, 1);

        // A wrong reference out of tolerance: placed by distance instead.
        let (r, _) = run(&grid, &[contour(4.4, "1.2.3.100", closed)], 1.0);
        assert_eq!(r.unwrap().min[2], 2);

        // No reference, between slices beyond tolerance: dropped.
        let (r, s) = run(&grid, &[contour(5.0, "", closed)], 0.5);
        assert!(r.is_none());
        assert_eq!(s.dropped, 1);
        assert_eq!(s.worst_dropped_mm, Some(1.0));

        // Beyond the stack.
        let (_, s) = run(&grid, &[contour(20.0, "", closed)], 1.0);
        assert_eq!(s.dropped, 1);
    }

    #[test]
    fn a_missing_instance_drops_its_contours() {
        let mut headers = axial_stack(5, 2.0, 8);
        headers.remove(2); // z = 4
        let grid = ImageGrid::from_headers(&headers).unwrap();
        let (r, s) = run(
            &grid,
            &[contour(
                4.0,
                "1.2.3.102",
                ContourGeometricType::ClosedPlanar,
            )],
            1.0,
        );
        assert!(r.is_none());
        assert_eq!(s.dropped, 1);
        assert_eq!(s.worst_dropped_mm, Some(2.0));
    }

    #[test]
    fn tilted_open_and_point_contours_are_skipped() {
        let grid = ImageGrid::from_headers(&axial_stack(5, 2.0, 8)).unwrap();
        let tilted = SourceContour {
            kind: ContourGeometricType::ClosedPlanar,
            ref_sop: String::new(),
            points: vec![
                [1.0, 1.0, 4.0],
                [5.0, 1.0, 4.5],
                [5.0, 4.0, 4.5],
                [1.0, 4.0, 4.0],
            ],
        };
        let point = SourceContour {
            kind: ContourGeometricType::Point,
            ref_sop: String::new(),
            points: vec![[1.0, 1.0, 4.0]],
        };
        let line = SourceContour {
            kind: ContourGeometricType::ClosedPlanar,
            ref_sop: String::new(),
            points: vec![[1.0, 1.0, 4.0], [2.0, 2.0, 4.0], [3.0, 3.0, 4.0]],
        };
        let open = contour(4.0, "", ContourGeometricType::OpenPlanar);
        let (r, s) = run(&grid, &[tilted, point, line, open], 1.0);
        assert!(r.is_none());
        assert_eq!((s.tilted, s.point, s.degenerate, s.open), (1, 1, 1, 1));
    }

    #[test]
    fn contours_on_one_slice_combine_even_odd_whatever_their_type() {
        let grid = ImageGrid::from_headers(&axial_stack(1, 2.0, 10)).unwrap();
        let z = 0.0;
        let ring = |a: f64, b: f64, kind| SourceContour {
            kind,
            ref_sop: String::new(),
            points: vec![[a, a, z], [b, a, z], [b, b, z], [a, b, z]],
        };
        let (r, s) = run(
            &grid,
            &[
                ring(0.5, 8.5, ContourGeometricType::ClosedPlanar),
                ring(2.5, 6.5, ContourGeometricType::ClosedPlanar),
            ],
            1.0,
        );
        assert_eq!(r.unwrap().pixels, 64 - 16);
        assert_eq!(s.empty_slices, 0);

        // A sliver on its own slice is reported.
        let sliver = SourceContour {
            kind: ContourGeometricType::ClosedPlanar,
            ref_sop: String::new(),
            points: vec![[2.1, 2.1, z], [2.9, 2.1, z], [2.9, 6.9, z], [2.1, 6.9, z]],
        };
        let (r, s) = run(&grid, &[sliver], 1.0);
        assert!(r.is_none());
        assert_eq!(s.empty_slices, 1);
    }
}
