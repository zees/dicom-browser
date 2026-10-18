//! Coarse grids of exact SDF values that give tight lower bounds.
//!
//! An SDF `f` with Lipschitz constant `L`, sampled exactly at the corners of
//! a grid, is bounded below everywhere in the grid by
//! `f(c) − L · |p − c|` for the nearest corner `c`. Unions and the structure
//! tree use the bound to skip shapes that cannot matter at a point. Inside
//! a shape's bounding box this is far tighter than the box distance, which
//! is all they had before. The bound is never used as a value, only to
//! decide that a value need not be computed, so nothing it accelerates
//! changes.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use glam::Vec3;
use rayon::prelude::*;

use crate::aabb::Aabb;
use crate::sdf::Sdf;

/// Corners per grid at most; coarser spacing for larger boxes.
const MAX_CORNERS: usize = 400_000;

pub struct BoundGrid {
    min: Vec3,
    h: f32,
    inv_h: f32,
    n: [usize; 3],
    values: Vec<f32>,
    lipschitz: f32,
}

/// A summary: the values themselves follow from the shape, and printing
/// them would make shape keys ([`GridCache`]) huge.
impl std::fmt::Debug for BoundGrid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BoundGrid({:?} × {} mm)", self.n, self.h)
    }
}

impl BoundGrid {
    /// Sample `sdf` over `bbox` every `h` mm (or coarser, to stay below
    /// [`MAX_CORNERS`]). `None` for an empty or unbounded box.
    pub fn build(sdf: &Sdf, bbox: Aabb, h: f32) -> Option<Self> {
        if bbox.is_empty() || bbox.size().max_element() > 5_000.0 {
            return None;
        }
        let size = bbox.size();
        let mut h = h;
        let corners = |h: f32| (size / h).ceil().as_uvec3() + 1;
        while {
            let c = corners(h);
            c.x as usize * c.y as usize * c.z as usize > MAX_CORNERS
        } {
            h *= 1.25;
        }
        let c = corners(h);
        let n = [c.x as usize, c.y as usize, c.z as usize];
        let min = bbox.min;
        let values = (0..n[2])
            .into_par_iter()
            .flat_map_iter(|k| {
                (0..n[1]).flat_map(move |j| {
                    (0..n[0])
                        .map(move |i| sdf.eval(min + Vec3::new(i as f32, j as f32, k as f32) * h))
                })
            })
            .collect();
        Some(Self {
            min,
            h,
            inv_h: 1.0 / h,
            n,
            values,
            lipschitz: sdf.lipschitz(),
        })
    }

    /// A lower bound on the sampled SDF at `p`; `−∞` outside the grid.
    #[inline]
    pub fn lower(&self, p: Vec3) -> f32 {
        // Nearest corner by truncation (no libm `round`: the baseline
        // target has no rounding instruction, and this is hot).
        let g = (p - self.min) * self.inv_h + Vec3::splat(0.5);
        if g.x < 0.0 || g.y < 0.0 || g.z < 0.0 {
            return f32::NEG_INFINITY;
        }
        let (i, j, k) = (g.x as usize, g.y as usize, g.z as usize);
        if i >= self.n[0] || j >= self.n[1] || k >= self.n[2] {
            return f32::NEG_INFINITY;
        }
        let corner = self.min + Vec3::new(i as f32, j as f32, k as f32) * self.h;
        let v = self.values[(k * self.n[1] + j) * self.n[0] + i];
        // A hair below the bound, so float rounding can never make a skip
        // change a result.
        v - self.lipschitz * (p - corner).length() - 1e-4 * (1.0 + v.abs())
    }

    pub fn corners(&self) -> usize {
        self.values.len()
    }
}

/// Grids already built while accelerating one tree, by shape, box and
/// spacing: the same shape is often cloned into several places (the cavity
/// shapes the skull, the diploë, the sinuses, the scalp), and needs one
/// grid.
#[derive(Default)]
pub struct GridCache {
    grids: HashMap<u64, Option<Arc<BoundGrid>>>,
}

impl GridCache {
    pub fn get(&mut self, sdf: &Sdf, bbox: Aabb, h: f32) -> Option<Arc<BoundGrid>> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{sdf:?}").hash(&mut hasher);
        for v in [bbox.min, bbox.max] {
            v.to_array().map(f32::to_bits).hash(&mut hasher);
        }
        h.to_bits().hash(&mut hasher);
        self.grids
            .entry(hasher.finish())
            .or_insert_with(|| BoundGrid::build(sdf, bbox, h).map(Arc::new))
            .clone()
    }
}
