//! A built phantom of any kind (plan-61 §4.1): the structure tree, the region
//! worth rendering, and what the renderer and exporters need besides.
//!
//! Each kind has its own builder ([`Anatomy::build`](crate::Anatomy::build)
//! for the head); the renderer, the label pass and the ROI masks only see a
//! [`Phantom`].

use crate::aabb::Aabb;
use crate::anatomy::Lesion;
use crate::roi::{RoiMask, roi_masks};
use crate::tree::{StructureInfo, StructureTree};
use crate::volume::Volume;

/// A built phantom.
pub struct Phantom {
    tree: StructureTree,
    bounds: Aabb,
    seed: u64,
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
            warnings: Vec::new(),
            lesions: Vec::new(),
        }
    }

    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings = warnings;
        self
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
    /// (plan-58 §4.2, plan-61 §4.3). ROIs with no voxel on the grid are left
    /// out.
    pub fn roi_masks(&self, labels: &Volume<u16>) -> Vec<RoiMask> {
        roi_masks(labels, self.structures())
    }
}
