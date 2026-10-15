//! Closed contours around the set pixels of a binary slice: marching squares
//! at the half-way level (plan-58 §7.3).
//!
//! Every contour vertex lies half-way between a set and an unset pixel centre,
//! so a pixel centre is inside the contours (by the even-odd rule) exactly
//! when the pixel is set. Holes come out as separate loops wound the other
//! way; diagonal-only neighbours are kept apart (4-connectivity).

use std::collections::HashMap;

/// One closed loop in pixel coordinates (`[column, row]`, pixel centres at
/// integers), first point not repeated at the end.
pub type Loop = Vec<[f64; 2]>;

/// The loops around the set pixels of a `width × height` mask (row-major).
pub fn trace(mask: &[bool], width: usize, height: usize) -> Vec<Loop> {
    assert_eq!(mask.len(), width * height, "mask size");
    // Doubled coordinates: pixel (i, j) of a one-pixel padded frame sits at
    // (2i, 2j); edge midpoints land on odd coordinates, all integers.
    let at = |i: isize, j: isize| -> bool {
        let (i, j) = (i - 1, j - 1);
        i >= 0
            && j >= 0
            && (i as usize) < width
            && (j as usize) < height
            && mask[j as usize * width + i as usize]
    };
    type P = (i64, i64);
    let mut next: HashMap<P, P> = HashMap::new();
    for j in 0..=height as isize {
        for i in 0..=width as isize {
            // Cell corners: top-left, top-right, bottom-right, bottom-left.
            let c = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
            let (x, y) = (2 * i as i64, 2 * j as i64);
            let corner = [(x, y), (x + 2, y), (x + 2, y + 2), (x, y + 2)];
            // Edge midpoints: top, right, bottom, left.
            let mid = [(x + 1, y), (x + 2, y + 1), (x + 1, y + 2), (x, y + 1)];
            for (e1, e2) in cell_segments(c) {
                let (p, q) = (mid[e1], mid[e2]);
                // Orient so the set side is on the left (in x-right, y-down
                // coordinates: positive cross product).
                let set = set_side_corner(c, e1, e2);
                let f = corner[set];
                let cross = (q.0 - p.0) * (f.1 - p.1) - (q.1 - p.1) * (f.0 - p.0);
                let (from, to) = if cross > 0 { (p, q) } else { (q, p) };
                next.insert(from, to);
            }
        }
    }

    let mut loops = Vec::new();
    while let Some(&start) = next.keys().next() {
        let mut pts: Vec<P> = Vec::new();
        let mut p = start;
        while let Some(q) = next.remove(&p) {
            pts.push(p);
            p = q;
        }
        // Drop vertices on straight runs; corners and diagonals stay.
        let n = pts.len();
        let kept: Vec<P> = (0..n)
            .filter(|&k| {
                let (a, b, c) = (pts[(k + n - 1) % n], pts[k], pts[(k + 1) % n]);
                (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0) != 0
            })
            .map(|k| pts[k])
            .collect();
        loops.push(
            kept.into_iter()
                // Back from the doubled, padded frame to pixel coordinates.
                .map(|(x, y)| [x as f64 / 2.0 - 1.0, y as f64 / 2.0 - 1.0])
                .collect(),
        );
    }
    // Deterministic order: by first point.
    loops.sort_by(|a: &Loop, b: &Loop| {
        a[0][1]
            .total_cmp(&b[0][1])
            .then(a[0][0].total_cmp(&b[0][0]))
    });
    loops
}

/// Signed area of a loop in pixel units: positive for an outer boundary,
/// negative for a hole (with [`trace`]'s winding).
pub fn signed_area(l: &Loop) -> f64 {
    let n = l.len();
    (0..n)
        .map(|k| {
            let (a, b) = (l[k], l[(k + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum::<f64>()
        / 2.0
}

/// Even-odd point-in-polygon test over all loops.
pub fn inside(loops: &[Loop], x: f64, y: f64) -> bool {
    let mut odd = false;
    for l in loops {
        let n = l.len();
        for k in 0..n {
            let (a, b) = (l[k], l[(k + 1) % n]);
            if (a[1] > y) != (b[1] > y) {
                let t = (y - a[1]) / (b[1] - a[1]);
                if x < a[0] + t * (b[0] - a[0]) {
                    odd = !odd;
                }
            }
        }
    }
    odd
}

/// Pairs of cell edges (0 top, 1 right, 2 bottom, 3 left) joined by a
/// contour segment, for corners `[tl, tr, br, bl]`.
fn cell_segments(c: [bool; 4]) -> Vec<(usize, usize)> {
    match c {
        [false, false, false, false] | [true, true, true, true] => vec![],
        // One corner set, or all but one: the segment cuts that corner off.
        [true, false, false, false] | [false, true, true, true] => vec![(0, 3)],
        [false, true, false, false] | [true, false, true, true] => vec![(0, 1)],
        [false, false, true, false] | [true, true, false, true] => vec![(1, 2)],
        [false, false, false, true] | [true, true, true, false] => vec![(2, 3)],
        // Two neighbouring corners: a straight cut.
        [true, true, false, false] | [false, false, true, true] => vec![(3, 1)],
        [false, true, true, false] | [true, false, false, true] => vec![(0, 2)],
        // Diagonal pair: two cuts, keeping the set corners apart.
        [true, false, true, false] => vec![(0, 3), (1, 2)],
        [false, true, false, true] => vec![(0, 1), (2, 3)],
    }
}

/// A set corner on the set side of the segment between edges `e1` and `e2`.
fn set_side_corner(c: [bool; 4], e1: usize, e2: usize) -> usize {
    // The corner both edges touch, if any: top+left → tl, top+right → tr,
    // right+bottom → br, bottom+left → bl.
    let shared = match (e1.min(e2), e1.max(e2)) {
        (0, 3) => Some(0),
        (0, 1) => Some(1),
        (1, 2) => Some(2),
        (2, 3) => Some(3),
        _ => None,
    };
    match shared {
        Some(k) if c[k] => k,
        // The cut-off corner is unset: the set side is across the cut.
        Some(k) => (k + 2) % 4,
        // Straight cut: any set corner.
        None => (0..4).find(|&k| c[k]).unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;

    fn check(mask: &[bool], w: usize, h: usize) -> Vec<Loop> {
        let loops = trace(mask, w, h);
        for j in 0..h {
            for i in 0..w {
                assert_eq!(
                    inside(&loops, i as f64, j as f64),
                    mask[j * w + i],
                    "pixel {i},{j}"
                );
            }
        }
        loops
    }

    #[test]
    fn a_square_is_one_loop() {
        let (w, h) = (6, 5);
        let mut m = vec![false; w * h];
        for j in 1..4 {
            for i in 1..5 {
                m[j * w + i] = true;
            }
        }
        let loops = check(&m, w, h);
        assert_eq!(loops.len(), 1);
        assert!(signed_area(&loops[0]) > 0.0);
        // Straight runs are dropped: 8 vertices (corners cut diagonally).
        assert_eq!(loops[0].len(), 8);
    }

    #[test]
    fn a_ring_has_a_hole_wound_the_other_way() {
        let (w, h) = (7, 7);
        let m: Vec<bool> = (0..w * h)
            .map(|n| {
                let (i, j) = ((n % w) as i32 - 3, (n / w) as i32 - 3);
                let r = i.abs().max(j.abs());
                (1..=2).contains(&r)
            })
            .collect();
        let loops = check(&m, w, h);
        assert_eq!(loops.len(), 2);
        let areas: Vec<f64> = loops.iter().map(signed_area).collect();
        assert!(areas.iter().any(|a| *a > 0.0) && areas.iter().any(|a| *a < 0.0));
    }

    #[test]
    fn diagonal_neighbours_stay_apart() {
        let m = vec![true, false, false, true];
        let loops = check(&m, 2, 2);
        assert_eq!(loops.len(), 2);
    }

    #[test]
    fn random_masks_are_reproduced_exactly() {
        let mut rng = SplitMix64::new(4);
        for _ in 0..200 {
            let (w, h) = (
                1 + (rng.next_u64() % 12) as usize,
                1 + (rng.next_u64() % 12) as usize,
            );
            let m: Vec<bool> = (0..w * h).map(|_| rng.unit() < 0.45).collect();
            check(&m, w, h);
        }
    }

    #[test]
    fn edges_of_the_frame_close() {
        let m = vec![true; 9];
        let loops = check(&m, 3, 3);
        assert_eq!(loops.len(), 1);
    }
}
