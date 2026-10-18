//! A built phantom of any kind (plan-61 §4.1): the structure tree, the region
//! worth rendering, and what the renderer and exporters need besides.
//!
//! Each kind has its own builder ([`Anatomy::build`](crate::Anatomy::build)
//! for the head); the renderer, the label pass and the ROI masks only see a
//! [`Phantom`].

use glam::Vec3;
use rayon::prelude::*;

use crate::aabb::Aabb;
use crate::anatomy::Lesion;
use crate::contour::{Loop, trace_refined};
use crate::grid::Grid;
use crate::roi::{RoiMask, in_subtree, roi_masks};
use crate::tree::{RoiRule, StructureId, StructureInfo, StructureTree};
use crate::volume::Volume;

/// Halvings of a pixel edge when a contour vertex is placed on the
/// boundary: 1/256 of a pixel.
const BISECTIONS: usize = 8;

/// A built phantom.
pub struct Phantom {
    tree: StructureTree,
    bounds: Aabb,
    seed: u64,
    background_hu: Option<f32>,
    warnings: Vec<String>,
    lesions: Vec<Lesion>,
}

impl Phantom {
    /// A phantom of `tree` whose interesting region is `bounds`. `seed` keys
    /// textures, sample jitter and noise; 0 for a kind with nothing random.
    pub fn new(tree: StructureTree, bounds: Aabb, seed: u64) -> Self {
        Self {
            tree,
            bounds,
            seed,
            background_hu: None,
            warnings: Vec::new(),
            lesions: Vec::new(),
        }
    }

    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings = warnings;
        self
    }

    /// A fixed CT value outside every structure, instead of air's table
    /// entry.
    pub fn with_background_hu(mut self, hu: f32) -> Self {
        self.background_hu = Some(hu);
        self
    }

    pub fn background_hu(&self) -> Option<f32> {
        self.background_hu
    }

    pub fn with_lesions(mut self, lesions: Vec<Lesion>) -> Self {
        self.lesions = lesions;
        self
    }

    pub fn tree(&self) -> &StructureTree {
        &self.tree
    }

    /// Every structure; `structures()[i].id == i + 1`.
    pub fn structures(&self) -> &[StructureInfo] {
        self.tree.structures()
    }

    /// The region worth rendering, with some air around the body.
    pub fn bounds(&self) -> Aabb {
        self.bounds
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// What the user should know about how the phantom came out ("Placed 8
    /// of 10 metastases").
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The head's metastases as placed, in ROI order (`GTV1` first); empty
    /// for the other kinds.
    pub fn lesions(&self) -> &[Lesion] {
        &self.lesions
    }

    /// The ROI masks on the grid of `labels`, a label volume of this phantom
    /// (plan-58 §4.2, plan-61 §4.3), in structure order. A
    /// [`RoiRule::Subtree`] ROI comes from the labels, a [`RoiRule::Own`] one
    /// from its own shape at each voxel centre. ROIs with no voxel on the
    /// grid are left out.
    pub fn roi_masks(&self, labels: &Volume<u16>) -> Vec<RoiMask> {
        let own = |s: &StructureInfo| s.roi && s.roi_rule == RoiRule::Own;
        if !self.structures().iter().any(own) {
            return roi_masks(labels, self.structures());
        }
        // The subtree rule over the rest: an `Own` structure is no ROI there.
        let subtree: Vec<StructureInfo> = self
            .structures()
            .iter()
            .map(|s| StructureInfo {
                roi: s.roi && !own(s),
                ..s.clone()
            })
            .collect();
        let mut masks = roi_masks(labels, &subtree);
        masks.extend(
            self.structures()
                .par_iter()
                .filter(|s| own(s))
                .filter_map(|s| self.own_mask(s.id, &labels.grid))
                .collect::<Vec<_>>(),
        );
        masks.sort_by_key(|m| m.id);
        masks
    }

    /// Whether a point lies in ROI `id`, by the rule its mask in
    /// [`roi_masks`](Self::roi_masks) follows: the same answer at every
    /// voxel centre, and defined everywhere in between. `None` for an id
    /// that is no structure.
    pub fn roi_contains(&self, id: StructureId) -> Option<Box<dyn Fn(Vec3) -> bool + Sync + '_>> {
        let info = self.tree.info(id)?;
        if info.roi_rule == RoiRule::Own {
            let (inside, _) = self.tree.own_shape(id)?;
            return Some(Box::new(inside));
        }
        let structures = self.structures();
        let member: Vec<bool> = (0..=structures.len())
            .map(|l| in_subtree(l as StructureId, id, structures))
            .collect();
        Some(Box::new(move |p| member[self.tree.label_at(p) as usize]))
    }

    /// The contours of `mask`, a mask of [`roi_masks`](Self::roi_masks) on
    /// `grid`, per slice of it (plan-61 §4.3): marching squares whose
    /// vertices lie on the ROI's boundary, found by bisection between the
    /// pixel centres either side of it, instead of half-way between them. A
    /// structure a few pixels across keeps its size; pixel centres are still
    /// inside the contours exactly when they are in the mask. Each loop is
    /// in `[i, j]` pixel coordinates of slice `k`, paired with that `k`.
    pub fn roi_contours(&self, mask: &RoiMask, grid: &Grid) -> Vec<(usize, Loop)> {
        let [w, h, d] = mask.dims;
        let Some(contains) = self.roi_contains(mask.id) else {
            return Vec::new();
        };
        let [i0, j0] = [mask.min[0] as isize, mask.min[1] as isize];
        let n = [grid.nx() as isize, grid.ny() as isize];
        let mut out = Vec::new();
        for kk in 0..d {
            let k = mask.min[2] + kk;
            let plane = &mask.occupancy[kk * w * h..(kk + 1) * w * h];
            if !plane.iter().any(|v| *v) {
                continue;
            }
            let crossing = |inn: [isize; 2], out: [isize; 2]| {
                let (a, b) = ([i0 + inn[0], j0 + inn[1]], [i0 + out[0], j0 + out[1]]);
                // Off the grid nothing is known about the outside: half-way.
                if !(0..n[0]).contains(&b[0]) || !(0..n[1]).contains(&b[1]) {
                    return 0.5;
                }
                let at = |t: f64| {
                    let f = |a: isize, b: isize| (a as f64 + t * (b - a) as f64) as f32;
                    contains(grid.center_f32(f(a[0], b[0]), f(a[1], b[1]), k as f32))
                };
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..BISECTIONS {
                    let mid = 0.5 * (lo + hi);
                    if at(mid) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                0.5 * (lo + hi)
            };
            for l in trace_refined(plane, w, h, crossing) {
                let l = l
                    .into_iter()
                    .map(|[x, y]| [mask.min[0] as f64 + x, mask.min[1] as f64 + y])
                    .collect();
                out.push((k, l));
            }
        }
        out
    }

    /// The voxels of `grid` whose centre is inside structure `id`'s own
    /// shape, cropped to them.
    fn own_mask(&self, id: StructureId, grid: &Grid) -> Option<RoiMask> {
        let (inside, bbox) = self.tree.own_shape(id)?;
        // The box's voxel range: every corner, one voxel of margin.
        let mut lo = [i64::MAX; 3];
        let mut hi = [i64::MIN; 3];
        for c in bbox.corners() {
            let v = grid.world_to_voxel(c.as_dvec3()).to_array();
            for a in 0..3 {
                lo[a] = lo[a].min(v[a].floor() as i64 - 1);
                hi[a] = hi[a].max(v[a].ceil() as i64 + 1);
            }
        }
        let n = grid.dims.map(|d| d as i64);
        let lo: [usize; 3] = std::array::from_fn(|a| lo[a].clamp(0, n[a]) as usize);
        let hi: [usize; 3] = std::array::from_fn(|a| hi[a].clamp(0, n[a] - 1) as usize);
        if (0..3).any(|a| lo[a] > hi[a]) {
            return None;
        }
        let dims = [hi[0] - lo[0] + 1, hi[1] - lo[1] + 1, hi[2] - lo[2] + 1];
        let occupancy: Vec<bool> = (0..dims[2])
            .into_par_iter()
            .flat_map_iter(|kk| {
                let inside = &inside;
                (0..dims[1]).flat_map(move |jj| {
                    (0..dims[0]).map(move |ii| {
                        let (i, j, k) = (lo[0] + ii, lo[1] + jj, lo[2] + kk);
                        inside(grid.center_f32(i as f32, j as f32, k as f32))
                    })
                })
            })
            .collect();
        crop(id, lo, dims, &occupancy)
    }
}

/// The part of a mask at `min` with `dims` that holds its set voxels.
fn crop(id: StructureId, min: [usize; 3], dims: [usize; 3], occ: &[bool]) -> Option<RoiMask> {
    let mut b = [usize::MAX, usize::MAX, usize::MAX, 0, 0, 0];
    for (n, _) in occ.iter().enumerate().filter(|(_, v)| **v) {
        let v = [n % dims[0], n / dims[0] % dims[1], n / (dims[0] * dims[1])];
        for a in 0..3 {
            b[a] = b[a].min(v[a]);
            b[a + 3] = b[a + 3].max(v[a]);
        }
    }
    if b[0] == usize::MAX {
        return None;
    }
    let size = [b[3] - b[0] + 1, b[4] - b[1] + 1, b[5] - b[2] + 1];
    let mut occupancy = Vec::with_capacity(size[0] * size[1] * size[2]);
    for k in b[2]..=b[5] {
        for j in b[1]..=b[4] {
            let row = (k * dims[1] + j) * dims[0];
            occupancy.extend_from_slice(&occ[row + b[0]..=row + b[3]]);
        }
    }
    Some(RoiMask {
        id,
        min: [min[0] + b[0], min[1] + b[1], min[2] + b[2]],
        dims: size,
        occupancy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contour::{inside, signed_area};
    use crate::ct::render_labels;
    use crate::sdf::Sdf;
    use crate::tissue::Tissue;
    use crate::tree::Node;

    /// Every vertex of `id`'s contours on a 1 mm grid, in patient mm,
    /// with each slice's loops checked against the mask.
    fn vertices(phantom: &Phantom, id: StructureId) -> (Vec<Vec3>, Vec<(f32, f64)>) {
        let grid = Grid::iso(&phantom.bounds(), 1.0);
        let labels = render_labels(phantom, &grid, None).unwrap();
        let masks = phantom.roi_masks(&labels);
        let mask = masks.iter().find(|m| m.id == id).unwrap();
        let contours = phantom.roi_contours(mask, &grid);
        assert!(!contours.is_empty());
        let mut per_slice: std::collections::BTreeMap<usize, Vec<Loop>> = Default::default();
        let mut points = Vec::new();
        for (k, l) in &contours {
            points.extend(
                l.iter()
                    .map(|[x, y]| grid.center_f32(*x as f32, *y as f32, *k as f32)),
            );
            per_slice.entry(*k).or_default().push(l.clone());
        }
        let [w, h, _] = mask.dims;
        let mut areas = Vec::new();
        for (k, loops) in &per_slice {
            let kk = k - mask.min[2];
            for j in 0..h {
                for i in 0..w {
                    let (x, y) = ((mask.min[0] + i) as f64, (mask.min[1] + j) as f64);
                    assert_eq!(inside(loops, x, y), mask.occupancy[(kk * h + j) * w + i]);
                }
            }
            let z = grid.center_f32(0.0, 0.0, *k as f32).z;
            areas.push((z, loops.iter().map(signed_area).sum()));
        }
        (points, areas)
    }

    fn sphere(key: &'static str, c: Vec3, r: f32) -> Node {
        Node::new(key, key, Tissue::Muscle, Sdf::sphere(c, r)).roi([255, 0, 0])
    }

    /// A ball a few pixels across: its contours lie on its surface (to the
    /// 0.05 pixel vertices keep from pixel centres), not up to half a pixel
    /// off it, and enclose its cross-sections.
    #[test]
    fn small_roi_contours_lie_on_the_surface() {
        let (c, r) = (Vec3::new(0.37, 0.21, 0.13), 2.3);
        let child = Node::new("core", "core", Tissue::Fat, Sdf::sphere(c, 1.0));
        let tree = StructureTree::build(vec![sphere("ball", c, r).child(child)]);
        let phantom = Phantom::new(tree, Aabb::around(Vec3::ZERO, Vec3::splat(6.0)), 0);
        let (points, areas) = vertices(&phantom, 1);
        for p in &points {
            assert!(((*p - c).length() - r).abs() < 0.06, "{p} off the surface");
        }
        for (z, area) in areas {
            let dz = z - c.z;
            if dz.abs() < r - 0.6 {
                let exact = std::f64::consts::PI * (r * r - dz * dz) as f64;
                assert!((area / exact - 1.0).abs() < 0.1, "z {z}: {area} vs {exact}");
            }
        }
    }

    /// An own-shape ROI is contoured on its own shape, also where an
    /// earlier structure covers it.
    #[test]
    fn own_shape_contours_lie_on_the_own_shape() {
        let (c, r) = (Vec3::new(1.4, 0.3, -0.2), 2.6);
        let tree = StructureTree::build(vec![
            sphere("first", Vec3::new(-1.0, 0.0, 0.0), 2.0),
            sphere("own", c, r).own_roi(),
        ]);
        let phantom = Phantom::new(tree, Aabb::around(Vec3::ZERO, Vec3::splat(6.0)), 0);
        let (points, _) = vertices(&phantom, 2);
        for p in &points {
            assert!(((*p - c).length() - r).abs() < 0.06, "{p} off the surface");
        }
    }
}
