//! ROI masks from the label volume (plan-58 §4.2).
//!
//! The label volume holds the *deepest* structure per voxel. An ROI is the
//! structure together with everything inside it: "Brain" includes the
//! ventricles, "External" the whole head. Masks are cropped to their own
//! bounding box; full-grid masks for a hundred ROIs would not fit in memory.

use rayon::prelude::*;

use crate::tree::{StructureId, StructureInfo};
use crate::volume::Volume;

/// One ROI on the label grid, cropped to the voxels it occupies.
#[derive(Clone, Debug, PartialEq)]
pub struct RoiMask {
    pub id: StructureId,
    /// Grid index `(i, j, k)` of the mask's voxel `(0, 0, 0)`.
    pub min: [usize; 3],
    /// `(nx, ny, nz)` of the mask.
    pub dims: [usize; 3],
    /// `i` fastest, then `j`, then `k`.
    pub occupancy: Vec<bool>,
}

impl RoiMask {
    pub fn voxel_count(&self) -> usize {
        self.occupancy.iter().filter(|v| **v).count()
    }
}

/// Masks of every structure marked `roi`, in `structures` order. ROIs with no
/// voxel on this grid are left out.
pub fn roi_masks(labels: &Volume<u16>, structures: &[StructureInfo]) -> Vec<RoiMask> {
    let g = &labels.grid;
    let (nx, ny) = (g.nx(), g.ny());
    let n_labels = structures.len() + 1;

    // Per raw label: its voxel bounding box, one parallel pass over slices.
    let empty = || vec![[usize::MAX, usize::MAX, usize::MAX, 0, 0, 0]; n_labels];
    let per_label = labels
        .data
        .par_chunks(nx * ny)
        .enumerate()
        .fold(empty, |mut acc, (k, slice)| {
            for (n, &l) in slice.iter().enumerate() {
                let (i, j) = (n % nx, n / nx);
                let b = &mut acc[l as usize];
                b[0] = b[0].min(i);
                b[1] = b[1].min(j);
                b[2] = b[2].min(k);
                b[3] = b[3].max(i);
                b[4] = b[4].max(j);
                b[5] = b[5].max(k);
            }
            acc
        })
        .reduce(empty, |mut a, b| {
            for (x, y) in a.iter_mut().zip(b) {
                for c in 0..3 {
                    x[c] = x[c].min(y[c]);
                    x[c + 3] = x[c + 3].max(y[c + 3]);
                }
            }
            a
        });

    structures
        .par_iter()
        .filter(|s| s.roi)
        .filter_map(|roi| {
            // `member[l]`: label `l` lies in this ROI's subtree.
            let member: Vec<bool> = (0..n_labels)
                .map(|l| in_subtree(l as StructureId, roi.id, structures))
                .collect();
            let mut b = [usize::MAX, usize::MAX, usize::MAX, 0, 0, 0];
            for (l, lb) in per_label.iter().enumerate() {
                if member[l] && lb[0] != usize::MAX {
                    for c in 0..3 {
                        b[c] = b[c].min(lb[c]);
                        b[c + 3] = b[c + 3].max(lb[c + 3]);
                    }
                }
            }
            if b[0] == usize::MAX {
                return None;
            }
            let min = [b[0], b[1], b[2]];
            let dims = [b[3] - b[0] + 1, b[4] - b[1] + 1, b[5] - b[2] + 1];
            let mut occupancy = Vec::with_capacity(dims[0] * dims[1] * dims[2]);
            for k in min[2]..min[2] + dims[2] {
                for j in min[1]..min[1] + dims[1] {
                    let row = g.index(min[0], j, k);
                    occupancy.extend(
                        labels.data[row..row + dims[0]]
                            .iter()
                            .map(|l| member[*l as usize]),
                    );
                }
            }
            Some(RoiMask {
                id: roi.id,
                min,
                dims,
                occupancy,
            })
        })
        .collect()
}

/// Whether `label` is `root` or lies below it, counting a structure that is
/// [`part_of`](StructureInfo::part_of) another as lying in that one's
/// subtree.
pub fn in_subtree(label: StructureId, root: StructureId, structures: &[StructureInfo]) -> bool {
    let info = |id: StructureId| (id as usize).checked_sub(1).and_then(|i| structures.get(i));
    let mut cur = Some(label);
    while let Some(id) = cur {
        if id == root {
            return true;
        }
        let s = info(id);
        if let Some(other) = s.and_then(|s| s.part_of)
            && other != id
            && in_subtree(other, root, structures)
        {
            return true;
        }
        cur = s.and_then(|s| s.parent);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anatomy::{Anatomy, PhantomParams};
    use crate::ct::{CtParams, CtRenderer};
    use crate::grid::Grid;

    #[test]
    fn rois_are_subtree_closures() {
        let a = Anatomy::build(&PhantomParams::default());
        let g = Grid::iso(&a.bounds(), 4.0);
        let out = CtRenderer::new(CtParams::default())
            .render(&a, &g, None)
            .unwrap();
        let masks = roi_masks(&out.labels, &out.structures);
        let by_key = |key: &str| {
            let id = out.structures.iter().find(|s| s.key == key).unwrap().id;
            masks.iter().find(|m| m.id == id).unwrap()
        };
        let count = |key: &str| {
            let id = out.structures.iter().find(|s| s.key == key).unwrap().id;
            out.labels.data.iter().filter(|l| **l == id).count()
        };
        let brain = by_key("brain");
        // Brain = itself and everything under it (sulci, white matter,
        // ventricles, deep grey matter …).
        let brain_id = out.structures.iter().find(|s| s.key == "brain").unwrap().id;
        let under_brain: usize = out
            .structures
            .iter()
            .filter(|s| in_subtree(s.id, brain_id, &out.structures))
            .map(|s| count(&s.key))
            .sum();
        assert!(under_brain > count("brain") + count("white_matter"));
        assert_eq!(brain.voxel_count(), under_brain);
        // External = every voxel that is not air.
        let external = by_key("external");
        let body = out.labels.data.iter().filter(|l| **l != 0).count();
        assert_eq!(external.voxel_count(), body);
        // Masks are cropped.
        assert!(brain.occupancy.len() < out.labels.data.len() / 2);
        // Masks follow structure order and contain only ROIs.
        let ids: Vec<_> = masks.iter().map(|m| m.id).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
        assert!(masks.iter().all(|m| out.structures[m.id as usize - 1].roi));
    }
}
