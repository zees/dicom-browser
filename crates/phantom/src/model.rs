//! A built phantom of any kind (plan-61 §4.1): the structure tree, the region
//! worth rendering, and what the renderer and exporters need besides.
//!
//! Each kind has its own builder ([`Anatomy::build`](crate::Anatomy::build)
//! for the head); the renderer, the label pass and the ROI masks only see a
//! [`Phantom`].

use rayon::prelude::*;

use crate::aabb::Aabb;
use crate::anatomy::Lesion;
use crate::grid::Grid;
use crate::roi::{RoiMask, roi_masks};
use crate::tree::{RoiRule, StructureId, StructureInfo, StructureTree};
use crate::volume::Volume;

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
