// ── Binary-mask operations for the MR surface pipeline ───────────────────────
//
// Everything here is pure and flat: `&[bool]` / `&[f32]` buffers in the layout
// `iso.rs` builds — `index = k * nx * ny + j * nx + i`, `dims = [nx, ny, nz]`,
// `spacing_mm = [dx, dy, dz]`. No egui, no DICOM, no logging: the caller owns
// the log line, these functions own the arithmetic (plan-38).
//
// The pipeline they exist for is
//
//     intensity ──Otsu──> mask ──components──> fill cavities ──> SDF ──> mesh
//
// Meshing the intensity volume directly is what produced the nested shells the
// MR 3-D view used to show: every dark↔bright transition *inside* the patient
// — sinuses, ventricles, the cortical-bone void — is an iso-surface of its own.
// A mask has no interior transitions, so its zero level is one surface.
//
// **Morphology is done with distance fields, not with structuring elements.**
// `euclidean_distance_transform` is exact and anisotropic: it takes millimetres
// per axis, so "erode by 4 mm" means 4 mm in every direction on a 1×1×4 mm MR
// stack, which a neighbourhood in index space emphatically does not.

use crate::ui::mpr_viewer::structure_mesh::euclidean_distance_transform;

/// Flat index of voxel `(i, j, k)` in the `iso.rs` layout.
#[inline]
fn idx(i: usize, j: usize, k: usize, dims: [usize; 3]) -> usize {
    k * dims[0] * dims[1] + j * dims[0] + i
}

/// `euclidean_distance_transform` is written for the `SignedDistanceField`
/// layout, which numbers its dimensions and spacing the other way round —
/// `(nz, ny, nx)` and `(dz, dy, dx)`. The flat memory layout is identical, so
/// this is purely an argument-ordering hazard, and it is contained here.
fn edt(features: &[bool], dims: [usize; 3], spacing_mm: [f32; 3], feature_value: bool) -> Vec<f32> {
    euclidean_distance_transform(
        features,
        (dims[2], dims[1], dims[0]),
        (spacing_mm[2], spacing_mm[1], spacing_mm[0]),
        feature_value,
    )
}

// ── Thresholding ─────────────────────────────────────────────────────────────

/// Voxels **strictly above** `threshold` — the foreground of an Otsu split.
///
/// Strict, and deliberately so: `otsu_threshold` returns the top of the
/// background class, and `extract_iso_mesh` likewise places its surface at
/// `value == threshold` with above counting as inside. A mask that included the
/// threshold value itself would disagree with both, and on flat synthetic data
/// — background exactly at the returned level — it would call the entire volume
/// foreground.
pub(super) fn binarize(data: &[f32], threshold: f32) -> Vec<bool> {
    data.iter().map(|&v| v > threshold).collect()
}

// ── Connected components ─────────────────────────────────────────────────────

/// What [`components_above_fraction`] found.
pub(super) struct Components {
    /// The input mask with the rejected components cleared.
    pub mask: Vec<bool>,
    /// Size in voxels of every component found, largest first — the histogram
    /// the caller logs.
    pub sizes: Vec<usize>,
    /// How many of them survived the fraction test.
    pub kept: usize,
}

/// Keep every 6-connected foreground component of at least `fraction` of the
/// largest one's size; clear the rest.
///
/// **Not "keep the largest".** A series missing one instance has a blank slice
/// through it, and a blank slice severs the body into two components — a
/// largest-only rule would silently delete half the patient. Noise speckle and
/// ghosting are orders of magnitude smaller than either half, so a fraction
/// separates them cleanly where a rank does not.
///
/// Iterative, never recursive: this runs on up to `MAX_ISO_VOXELS` voxels and a
/// recursive flood fill would exhaust the stack long before that.
pub(super) fn components_above_fraction(
    mask: &[bool],
    dims: [usize; 3],
    fraction: f32,
) -> Components {
    let n = mask.len();
    let mut label = vec![u32::MAX; n];
    let mut sizes: Vec<usize> = Vec::new();
    let mut queue: Vec<usize> = Vec::new();

    for seed in 0..n {
        if !mask[seed] || label[seed] != u32::MAX {
            continue;
        }
        let id = sizes.len() as u32;
        let mut size = 0usize;
        label[seed] = id;
        queue.clear();
        queue.push(seed);
        while let Some(v) = queue.pop() {
            size += 1;
            for nb in neighbours6(v, dims) {
                if mask[nb] && label[nb] == u32::MAX {
                    label[nb] = id;
                    queue.push(nb);
                }
            }
        }
        sizes.push(size);
    }

    let largest = sizes.iter().copied().max().unwrap_or(0);
    let floor = (largest as f32 * fraction).ceil() as usize;
    let keep: Vec<bool> = sizes.iter().map(|&s| s >= floor.max(1)).collect();
    let out: Vec<bool> = label
        .iter()
        .map(|&l| l != u32::MAX && keep[l as usize])
        .collect();

    let kept = keep.iter().filter(|&&k| k).count();
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    Components {
        mask: out,
        sizes,
        kept,
    }
}

/// The 6-connected in-bounds neighbours of a flat index.
fn neighbours6(v: usize, dims: [usize; 3]) -> impl Iterator<Item = usize> {
    let [nx, ny, nz] = dims;
    let plane = nx * ny;
    let k = v / plane;
    let rem = v % plane;
    let j = rem / nx;
    let i = rem % nx;
    [
        (i > 0).then(|| v - 1),
        (i + 1 < nx).then_some(v + 1),
        (j > 0).then(|| v - nx),
        (j + 1 < ny).then_some(v + nx),
        (k > 0).then(|| v - plane),
        (k + 1 < nz).then_some(v + plane),
    ]
    .into_iter()
    .flatten()
}

// ── Cavity filling ───────────────────────────────────────────────────────────

/// Fill every pocket of background the outside cannot reach.
///
/// Floods background 6-connectedly from the volume border; whatever it never
/// reaches is an interior cavity and becomes foreground. This is what takes the
/// sinuses, the oral cavity and the ventricles out of the body envelope.
///
/// **Out of bounds counts as background and every border voxel is a seed** — as
/// though the grid were padded with one voxel of air. Without that, a patient
/// touching the FOV edge (the neck leaving the bottom slice, shoulders clipped
/// laterally — the normal case, not the exception) would let the flood in
/// through the cut face and nothing would be filled at all.
pub(super) fn fill_cavities(mask: &[bool], dims: [usize; 3]) -> Vec<bool> {
    let [nx, ny, nz] = dims;
    let n = mask.len();
    let mut reached = vec![false; n];
    let mut queue: Vec<usize> = Vec::new();

    let seed = |v: usize, reached: &mut Vec<bool>, queue: &mut Vec<usize>| {
        if !mask[v] && !reached[v] {
            reached[v] = true;
            queue.push(v);
        }
    };
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let on_border =
                    i == 0 || j == 0 || k == 0 || i + 1 == nx || j + 1 == ny || k + 1 == nz;
                if on_border {
                    seed(idx(i, j, k, dims), &mut reached, &mut queue);
                }
            }
        }
    }

    while let Some(v) = queue.pop() {
        for nb in neighbours6(v, dims) {
            if !mask[nb] && !reached[nb] {
                reached[nb] = true;
                queue.push(nb);
            }
        }
    }

    // Foreground, plus every background voxel the outside air never reached.
    mask.iter()
        .zip(reached.iter())
        .map(|(&m, &r)| m || !r)
        .collect()
}

// ── Morphology ───────────────────────────────────────────────────────────────

/// Shrink the mask by `radius_mm`: keep voxels further than that from the
/// nearest background voxel. Strict, so a radius of 0 changes nothing.
pub(super) fn erode_at_radius(
    mask: &[bool],
    dims: [usize; 3],
    spacing_mm: [f32; 3],
    radius_mm: f32,
) -> Vec<bool> {
    let d_bg = edt(mask, dims, spacing_mm, false);
    d_bg.iter().map(|&d| d > radius_mm).collect()
}

/// Grow the mask by `radius_mm`: take every voxel within that of the mask.
pub(super) fn dilate_at_radius(
    mask: &[bool],
    dims: [usize; 3],
    spacing_mm: [f32; 3],
    radius_mm: f32,
) -> Vec<bool> {
    if !mask.iter().any(|&m| m) {
        return vec![false; mask.len()];
    }
    let d_fg = edt(mask, dims, spacing_mm, true);
    d_fg.iter().map(|&d| d <= radius_mm).collect()
}

/// Erode then dilate. Opening **keeps fat structures and discards thin ones**,
/// which is the whole reason it is here: subtracting the opening from a mask
/// isolates its shells and leaves its blobs behind. On a head MR that is what
/// separates the two skull tables from the frontal sinus, the mastoid air cells
/// and the ear canals — all of them dark, all of them at the same depth, but
/// blobs rather than shells.
pub(super) fn open_at_radius(
    mask: &[bool],
    dims: [usize; 3],
    spacing_mm: [f32; 3],
    radius_mm: f32,
) -> Vec<bool> {
    let eroded = erode_at_radius(mask, dims, spacing_mm, radius_mm);
    dilate_at_radius(&eroded, dims, spacing_mm, radius_mm)
}

/// Dilate then erode — bridges pinholes and hairline cracks without inflating
/// the shape.
pub(super) fn close_at_radius(
    mask: &[bool],
    dims: [usize; 3],
    spacing_mm: [f32; 3],
    radius_mm: f32,
) -> Vec<bool> {
    let dilated = dilate_at_radius(mask, dims, spacing_mm, radius_mm);
    erode_at_radius(&dilated, dims, spacing_mm, radius_mm)
}

// ── Signed distance ──────────────────────────────────────────────────────────

/// Signed distance to the mask boundary in millimetres: **negative inside**,
/// positive outside, zero on the surface — the same convention
/// `structure_mesh` uses.
///
/// Callers meshing this with `extract_iso_mesh` must pass the **negated** field:
/// the mesher treats *above* threshold as inside, and an SDF is below zero
/// there. Getting that backwards yields an inside-out surface that still
/// renders happily.
pub(super) fn mask_to_sdf(mask: &[bool], dims: [usize; 3], spacing_mm: [f32; 3]) -> Vec<f32> {
    let d_out = edt(mask, dims, spacing_mm, true);
    let d_in = edt(mask, dims, spacing_mm, false);
    d_out
        .iter()
        .zip(d_in.iter())
        .map(|(&o, &i)| o - i)
        .collect()
}

// ── The sandwich test ────────────────────────────────────────────────────────

/// Keep the candidates that have bright tissue on **both** sides along the body
/// surface's inward normal — the voxel-wise statement of "cortical bone is a
/// signal void between bright scalp and bright brain/CSF".
///
/// The normal comes from the body SDF's gradient (central differences), so
/// every candidate has one for free and the test carries no topology of its
/// own: it can accept an orbit rim and reject the sinus wall beside it.
///
/// Over the sinuses and the skull base one side is air, the test fails, and the
/// surface simply *stops* — a principled reason for the mesh to end at the
/// calvarium rather than inventing bone across the face.
///
/// `require_outer_bright` is what fat suppression turns off: with the scalp
/// dark, bright–dark–bright cannot hold on the outer side, and demanding it
/// would reject the entire skull.
pub(super) struct Sandwich {
    /// Intensity at or above which a sample counts as bright tissue — the Otsu
    /// split the body mask came from.
    pub bright_threshold: f32,
    /// How far to either side to look, in millimetres.
    pub probe_mm: f32,
    /// Whether the *outer* sample must be bright too. Off for fat-suppressed
    /// series, where the scalp is dark.
    pub require_outer_bright: bool,
}

pub(super) fn sandwich_test(
    intensity: &[f32],
    sdf: &[f32],
    candidates: &[bool],
    dims: [usize; 3],
    spacing_mm: [f32; 3],
    params: &Sandwich,
) -> Vec<bool> {
    let [nx, ny, nz] = dims;
    let mut out = vec![false; candidates.len()];
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let v = idx(i, j, k, dims);
                if !candidates[v] {
                    continue;
                }
                // The SDF grows outward, so its gradient points out of the
                // body and the inward normal is its negation.
                let Some(g) = sdf_gradient(sdf, dims, spacing_mm, i, j, k) else {
                    continue;
                };
                let inward = [-g[0], -g[1], -g[2]];
                let p = [
                    i as f32 * spacing_mm[0],
                    j as f32 * spacing_mm[1],
                    k as f32 * spacing_mm[2],
                ];
                let probe = params.probe_mm;
                let inner = sample_mm(
                    intensity,
                    dims,
                    spacing_mm,
                    [
                        p[0] + inward[0] * probe,
                        p[1] + inward[1] * probe,
                        p[2] + inward[2] * probe,
                    ],
                );
                let outer = sample_mm(
                    intensity,
                    dims,
                    spacing_mm,
                    [
                        p[0] - inward[0] * probe,
                        p[1] - inward[1] * probe,
                        p[2] - inward[2] * probe,
                    ],
                );
                let inner_ok = inner > params.bright_threshold;
                let outer_ok = !params.require_outer_bright || outer > params.bright_threshold;
                out[v] = inner_ok && outer_ok;
            }
        }
    }
    out
}

/// Unit gradient of the SDF at a voxel, by central differences in mm.
/// `None` where the field is flat (nothing to point at) — deep inside a large
/// uniform region, or on a degenerate grid.
fn sdf_gradient(
    sdf: &[f32],
    dims: [usize; 3],
    spacing_mm: [f32; 3],
    i: usize,
    j: usize,
    k: usize,
) -> Option<[f32; 3]> {
    let [nx, ny, nz] = dims;
    let at = |i: usize, j: usize, k: usize| sdf[idx(i, j, k, dims)];
    let axis = |lo: f32, hi: f32, a: usize, b: usize, d: f32| {
        let span = (b as f32 - a as f32) * d;
        if span > 0.0 { (hi - lo) / span } else { 0.0 }
    };
    let (i0, i1) = (i.saturating_sub(1), (i + 1).min(nx - 1));
    let (j0, j1) = (j.saturating_sub(1), (j + 1).min(ny - 1));
    let (k0, k1) = (k.saturating_sub(1), (k + 1).min(nz - 1));
    let g = [
        axis(at(i0, j, k), at(i1, j, k), i0, i1, spacing_mm[0]),
        axis(at(i, j0, k), at(i, j1, k), j0, j1, spacing_mm[1]),
        axis(at(i, j, k0), at(i, j, k1), k0, k1, spacing_mm[2]),
    ];
    let len = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
    (len > 1e-6).then(|| [g[0] / len, g[1] / len, g[2] / len])
}

/// Trilinear sample of `data` at a point in millimetres from voxel (0,0,0)'s
/// centre. Out-of-range coordinates clamp to the edge voxel.
fn sample_mm(data: &[f32], dims: [usize; 3], spacing_mm: [f32; 3], p_mm: [f32; 3]) -> f32 {
    let [nx, ny, nz] = dims;
    let coord = |v: f32, d: f32, n: usize| -> (usize, usize, f32) {
        let c = (v / d).clamp(0.0, (n - 1) as f32);
        let lo = c.floor() as usize;
        let hi = (lo + 1).min(n - 1);
        (lo, hi, c - lo as f32)
    };
    let (i0, i1, fi) = coord(p_mm[0], spacing_mm[0], nx);
    let (j0, j1, fj) = coord(p_mm[1], spacing_mm[1], ny);
    let (k0, k1, fk) = coord(p_mm[2], spacing_mm[2], nz);
    let at = |i: usize, j: usize, k: usize| data[idx(i, j, k, dims)];
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let c00 = lerp(at(i0, j0, k0), at(i1, j0, k0), fi);
    let c10 = lerp(at(i0, j1, k0), at(i1, j1, k0), fi);
    let c01 = lerp(at(i0, j0, k1), at(i1, j0, k1), fi);
    let c11 = lerp(at(i0, j1, k1), at(i1, j1, k1), fi);
    lerp(lerp(c00, c10, fj), lerp(c01, c11, fj), fk)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIMS: [usize; 3] = [20, 20, 20];
    const ISO: [f32; 3] = [1.0, 1.0, 1.0];

    fn strict_params() -> Sandwich {
        Sandwich {
            bright_threshold: 50.0,
            probe_mm: 3.0,
            require_outer_bright: true,
        }
    }

    fn empty(dims: [usize; 3]) -> Vec<bool> {
        vec![false; dims[0] * dims[1] * dims[2]]
    }

    /// A solid ball of `radius` voxels centred at `c`, in voxel units.
    fn ball(dims: [usize; 3], c: [f32; 3], radius: f32, mask: &mut [bool]) {
        for k in 0..dims[2] {
            for j in 0..dims[1] {
                for i in 0..dims[0] {
                    let d = (i as f32 - c[0]).powi(2)
                        + (j as f32 - c[1]).powi(2)
                        + (k as f32 - c[2]).powi(2);
                    if d <= radius * radius {
                        mask[idx(i, j, k, dims)] = true;
                    }
                }
            }
        }
    }

    #[test]
    fn cavity_fill_closes_an_interior_void() {
        let mut mask = empty(DIMS);
        ball(DIMS, [9.5, 9.5, 9.5], 8.0, &mut mask);
        // Punch a void well inside it.
        let mut hollow = mask.clone();
        for k in 7..12 {
            for j in 7..12 {
                for i in 7..12 {
                    hollow[idx(i, j, k, DIMS)] = false;
                }
            }
        }
        assert!(!hollow[idx(9, 9, 9, DIMS)], "the void is really open");

        let filled = fill_cavities(&hollow, DIMS);
        assert!(filled[idx(9, 9, 9, DIMS)], "interior void filled");
        assert!(!filled[idx(0, 0, 0, DIMS)], "outside air untouched");
        assert_eq!(filled, mask, "filling restores the solid ball exactly");
    }

    #[test]
    fn cavity_fill_survives_a_patient_touching_the_border() {
        // A ball clipped by the bottom slice, as a neck leaving the FOV is.
        // Without treating out-of-bounds as air and seeding *every* border
        // voxel, the flood walks in through the cut face and fills nothing.
        let mut mask = empty(DIMS);
        ball(DIMS, [9.5, 9.5, 3.0], 8.0, &mut mask);
        assert!(mask[idx(9, 9, 0, DIMS)], "the ball really reaches k=0");

        let mut hollow = mask.clone();
        for k in 3..6 {
            for j in 8..12 {
                for i in 8..12 {
                    hollow[idx(i, j, k, DIMS)] = false;
                }
            }
        }
        let filled = fill_cavities(&hollow, DIMS);
        assert!(filled[idx(9, 9, 4, DIMS)], "interior void still filled");
        assert!(!filled[idx(0, 0, 19, DIMS)], "nothing leaked into the air");
        assert_eq!(filled, mask);
    }

    #[test]
    fn components_keep_a_body_severed_by_a_blank_slice() {
        // One missing instance blanks a whole slice, cutting the body in two.
        let mut mask = empty(DIMS);
        for k in 0..DIMS[2] {
            for j in 5..15 {
                for i in 5..15 {
                    mask[idx(i, j, k, DIMS)] = true;
                }
            }
        }
        let halves = {
            let mut m = mask.clone();
            for j in 0..DIMS[1] {
                for i in 0..DIMS[0] {
                    m[idx(i, j, 10, DIMS)] = false;
                }
            }
            m
        };
        let c = components_above_fraction(&halves, DIMS, 0.05);
        assert_eq!(c.sizes.len(), 2, "severed into exactly two");
        assert_eq!(c.kept, 2, "both halves kept — never largest-only");
        assert_eq!(c.mask, halves, "nothing was dropped");
    }

    #[test]
    fn components_drop_speckle() {
        let mut mask = empty(DIMS);
        ball(DIMS, [9.5, 9.5, 9.5], 7.0, &mut mask);
        let mut noisy = mask.clone();
        noisy[idx(0, 0, 0, DIMS)] = true; // one speckle
        noisy[idx(19, 19, 19, DIMS)] = true; // and another

        let c = components_above_fraction(&noisy, DIMS, 0.05);
        assert_eq!(c.sizes.len(), 3);
        assert_eq!(c.kept, 1);
        assert_eq!(c.mask, mask, "the body survives, the speckle does not");
    }

    #[test]
    fn opening_separates_a_shell_from_a_blob() {
        // A 1-voxel-thick plate (the skull table) beside a fat cube (a sinus).
        let dims = [24, 24, 12];
        let mut mask = vec![false; dims[0] * dims[1] * dims[2]];
        for k in 2..10 {
            for i in 2..10 {
                mask[idx(i, 5, k, dims)] = true; // the shell
            }
        }
        for k in 3..9 {
            for j in 12..18 {
                for i in 12..18 {
                    mask[idx(i, j, k, dims)] = true; // the blob
                }
            }
        }
        let opened = open_at_radius(&mask, dims, ISO, 1.5);
        assert!(!opened[idx(5, 5, 5, dims)], "the shell does not survive");
        assert!(opened[idx(14, 14, 5, dims)], "the blob does");

        // Which makes the subtraction an isolator of shells.
        let shell: Vec<bool> = mask
            .iter()
            .zip(opened.iter())
            .map(|(&m, &o)| m && !o)
            .collect();
        assert!(shell[idx(5, 5, 5, dims)]);
        assert!(!shell[idx(14, 14, 5, dims)]);
    }

    #[test]
    fn sdf_is_negative_inside_and_positive_outside() {
        let mut mask = empty(DIMS);
        ball(DIMS, [9.5, 9.5, 9.5], 6.0, &mut mask);
        let sdf = mask_to_sdf(&mask, DIMS, ISO);
        assert!(sdf[idx(9, 9, 9, DIMS)] < 0.0, "inside is negative");
        assert!(sdf[idx(0, 0, 0, DIMS)] > 0.0, "outside is positive");
        // And it really is a distance: the centre is ~6 mm deep.
        assert!((sdf[idx(9, 9, 9, DIMS)] + 6.0).abs() < 1.5);
    }

    #[test]
    fn sandwich_rejects_a_void_open_to_air() {
        // A bright slab body with two dark voxels at the *same* depth: one is
        // a bone table with bright scalp outside and bright brain inside; the
        // other is the wall of a sinus, dark all the way inward.
        let dims = [32, 16, 8];
        let n = dims[0] * dims[1] * dims[2];
        let mut body = vec![false; n];
        for k in 0..dims[2] {
            for j in 0..dims[1] {
                for i in 4..28 {
                    body[idx(i, j, k, dims)] = true;
                }
            }
        }
        let sdf = mask_to_sdf(&body, dims, ISO);

        let mut intensity = vec![0.0f32; n];
        for (v, &inside) in body.iter().enumerate() {
            intensity[v] = if inside { 100.0 } else { 0.0 };
        }
        for k in 0..dims[2] {
            // j < 8: one dark voxel at i = 8, bright on both sides.
            for j in 0..8 {
                intensity[idx(8, j, k, dims)] = 0.0;
            }
            // j >= 8: a dark cavity from i = 8 inward.
            for j in 8..dims[1] {
                for i in 8..15 {
                    intensity[idx(i, j, k, dims)] = 0.0;
                }
            }
        }

        let mut candidates = vec![false; n];
        candidates[idx(8, 4, 4, dims)] = true; // the table
        candidates[idx(8, 12, 4, dims)] = true; // the sinus wall

        let kept = sandwich_test(&intensity, &sdf, &candidates, dims, ISO, &strict_params());
        assert!(kept[idx(8, 4, 4, dims)], "bone table is sandwiched");
        assert!(!kept[idx(8, 12, 4, dims)], "sinus wall is not");
    }

    #[test]
    fn fat_suppression_relaxes_only_the_outer_side() {
        // A dark voxel just under a dark scalp, bright brain inside: rejected
        // while the outer half is required, kept once it is relaxed.
        let dims = [32, 8, 8];
        let n = dims[0] * dims[1] * dims[2];
        let mut body = vec![false; n];
        for k in 0..dims[2] {
            for j in 0..dims[1] {
                for i in 4..28 {
                    body[idx(i, j, k, dims)] = true;
                }
            }
        }
        let sdf = mask_to_sdf(&body, dims, ISO);
        let mut intensity = vec![0.0f32; n];
        for (v, &inside) in body.iter().enumerate() {
            intensity[v] = if inside { 100.0 } else { 0.0 };
        }
        for k in 0..dims[2] {
            for j in 0..dims[1] {
                for i in 4..9 {
                    intensity[idx(i, j, k, dims)] = 0.0; // dark scalp + table
                }
            }
        }
        let mut candidates = vec![false; n];
        candidates[idx(8, 4, 4, dims)] = true;

        let strict = sandwich_test(&intensity, &sdf, &candidates, dims, ISO, &strict_params());
        assert!(!strict[idx(8, 4, 4, dims)]);
        let relaxed = sandwich_test(
            &intensity,
            &sdf,
            &candidates,
            dims,
            ISO,
            &Sandwich {
                require_outer_bright: false,
                ..strict_params()
            },
        );
        assert!(relaxed[idx(8, 4, 4, dims)]);
    }
}
