//! Sampling grids in patient space.

use glam::{DMat3, DVec3, Vec3};
use serde::{Deserialize, Serialize};

use crate::aabb::Aabb;

/// A regular voxel grid placed in patient (LPS) millimetres.
///
/// Index `(i, j, k)` is column, row and slice. Voxel `(0, 0, 0)` is centred on
/// `origin`; index `i` moves along `direction.x_axis`, `j` along
/// `direction.y_axis` and `k` along `direction.z_axis`. For an axial image
/// stack these are the DICOM row cosines, the column cosines and the slice
/// normal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Grid {
    /// `(nx, ny, nz)`: columns, rows, slices.
    pub dims: [u32; 3],
    /// `(dx, dy, dz)` in mm. `dz` is the slice spacing (increment).
    pub spacing: [f64; 3],
    /// Centre of voxel `(0, 0, 0)` in patient mm.
    pub origin: DVec3,
    /// Unit axis directions as columns (orthonormal, right-handed).
    pub direction: DMat3,
    /// Nominal slice thickness in mm: the slab a slice integrates over.
    /// Usually equal to `dz`; larger for overlapping thick slices.
    pub slab_thickness_mm: f64,
}

impl Grid {
    /// A grid along the patient axes with slices as thick as their spacing.
    pub fn axis_aligned(dims: [u32; 3], spacing: [f64; 3], origin: DVec3) -> Self {
        Self {
            dims,
            spacing,
            origin,
            direction: DMat3::IDENTITY,
            slab_thickness_mm: spacing[2],
        }
    }

    /// An isotropic axis-aligned grid with spacing `mm` that covers `bounds`.
    pub fn iso(bounds: &Aabb, mm: f64) -> Self {
        let min = bounds.min.as_dvec3();
        let size = bounds.size().as_dvec3();
        let n = |s: f64| ((s / mm).ceil() as u32).max(1) + 1;
        Self::axis_aligned([n(size.x), n(size.y), n(size.z)], [mm; 3], min)
    }

    pub fn nx(&self) -> usize {
        self.dims[0] as usize
    }

    pub fn ny(&self) -> usize {
        self.dims[1] as usize
    }

    pub fn nz(&self) -> usize {
        self.dims[2] as usize
    }

    /// Number of voxels.
    pub fn len(&self) -> usize {
        self.nx() * self.ny() * self.nz()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Linear index of `(i, j, k)`: `i` fastest, then `j`, then `k`.
    #[inline]
    pub fn index(&self, i: usize, j: usize, k: usize) -> usize {
        (k * self.ny() + j) * self.nx() + i
    }

    /// Patient position of a (possibly fractional) voxel index.
    pub fn voxel_to_world(&self, ijk: DVec3) -> DVec3 {
        let s = DVec3::from(self.spacing);
        self.origin + self.direction * (ijk * s)
    }

    /// Fractional voxel index of a patient position.
    pub fn world_to_voxel(&self, p: DVec3) -> DVec3 {
        let s = DVec3::from(self.spacing);
        (self.direction.inverse() * (p - self.origin)) / s
    }

    /// Axis directions as `f32` vectors, for the sampling hot loop.
    pub fn axes_f32(&self) -> [Vec3; 3] {
        [
            self.direction.x_axis.as_vec3(),
            self.direction.y_axis.as_vec3(),
            self.direction.z_axis.as_vec3(),
        ]
    }

    /// Whether the axes are the patient axes (within rounding).
    pub fn is_axis_aligned(&self) -> bool {
        self.direction.abs_diff_eq(DMat3::IDENTITY, 1e-9)
    }

    /// Patient-space box that encloses every voxel centre.
    pub fn bounds(&self) -> Aabb {
        let n = DVec3::new(
            self.nx().saturating_sub(1) as f64,
            self.ny().saturating_sub(1) as f64,
            self.nz().saturating_sub(1) as f64,
        );
        let corners = Aabb::new(Vec3::ZERO, n.as_vec3()).corners();
        Aabb::from_points(
            corners
                .iter()
                .map(|c| self.voxel_to_world(c.as_dvec3()).as_vec3()),
        )
    }

    /// Checks the grid is usable for rendering.
    pub fn validate(&self) -> Result<(), String> {
        if self.dims.contains(&0) {
            return Err(format!("empty dimension {:?}", self.dims));
        }
        if self.spacing.iter().any(|s| !s.is_finite() || *s <= 0.0) {
            return Err(format!("bad spacing {:?}", self.spacing));
        }
        if !self.slab_thickness_mm.is_finite() || self.slab_thickness_mm <= 0.0 {
            return Err(format!("bad slab thickness {}", self.slab_thickness_mm));
        }
        let d = self.direction;
        let ortho = (d.transpose() * d).abs_diff_eq(DMat3::IDENTITY, 1e-6);
        if !ortho || d.determinant() < 0.0 {
            return Err("direction is not a right-handed rotation".to_owned());
        }
        Ok(())
    }

    /// A hash of the grid's geometry. Seeds the acquisition noise, which
    /// (unlike anatomy textures) belongs to one particular grid.
    pub fn content_hash(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        let mut eat = |v: u64| h = crate::rng::mix64(h ^ v);
        self.dims.iter().for_each(|d| eat(*d as u64));
        self.spacing.iter().for_each(|s| eat(s.to_bits()));
        self.origin.to_array().iter().for_each(|o| eat(o.to_bits()));
        self.direction
            .to_cols_array()
            .iter()
            .for_each(|c| eat(c.to_bits()));
        eat(self.slab_thickness_mm.to_bits());
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oblique() -> Grid {
        let rot = DMat3::from_rotation_x(0.3) * DMat3::from_rotation_z(-0.7);
        Grid {
            dims: [10, 12, 14],
            spacing: [0.5, 0.75, 2.0],
            origin: DVec3::new(-30.0, 12.0, 4.0),
            direction: rot,
            slab_thickness_mm: 3.0,
        }
    }

    #[test]
    fn index_world_round_trip() {
        for g in [
            Grid::axis_aligned([4, 5, 6], [1.0, 2.0, 3.0], DVec3::new(1.0, 2.0, 3.0)),
            oblique(),
        ] {
            g.validate().unwrap();
            for ijk in [
                DVec3::ZERO,
                DVec3::new(3.0, 1.0, 5.0),
                DVec3::new(0.5, 2.25, 1.75),
            ] {
                let back = g.world_to_voxel(g.voxel_to_world(ijk));
                assert!(back.abs_diff_eq(ijk, 1e-9), "{ijk} -> {back}");
            }
        }
    }

    #[test]
    fn axis_aligned_steps_along_patient_axes() {
        let g = Grid::axis_aligned([4, 5, 6], [1.0, 2.0, 3.0], DVec3::new(10.0, 20.0, 30.0));
        assert_eq!(
            g.voxel_to_world(DVec3::new(1.0, 1.0, 1.0)),
            DVec3::new(11.0, 22.0, 33.0)
        );
        assert!(g.is_axis_aligned());
        assert!(!oblique().is_axis_aligned());
    }

    #[test]
    fn index_is_x_fastest() {
        let g = Grid::axis_aligned([4, 5, 6], [1.0; 3], DVec3::ZERO);
        assert_eq!(g.index(1, 0, 0), 1);
        assert_eq!(g.index(0, 1, 0), 4);
        assert_eq!(g.index(0, 0, 1), 20);
    }

    #[test]
    fn iso_covers_bounds() {
        let b = Aabb::new(Vec3::new(-10.0, -5.0, 0.0), Vec3::new(10.5, 5.0, 3.0));
        let g = Grid::iso(&b, 1.0);
        let gb = g.bounds();
        assert!(gb.contains_box(&b), "{gb:?} vs {b:?}");
    }

    #[test]
    fn validate_rejects_mirrored_axes() {
        let mut g = Grid::axis_aligned([2, 2, 2], [1.0; 3], DVec3::ZERO);
        g.direction.z_axis = -g.direction.z_axis;
        assert!(g.validate().is_err());
    }

    #[test]
    fn content_hash_depends_on_geometry() {
        let a = Grid::axis_aligned([4, 5, 6], [1.0; 3], DVec3::ZERO);
        let mut b = a.clone();
        b.spacing[0] = 1.1;
        assert_ne!(a.content_hash(), b.content_hash());
        assert_eq!(a.content_hash(), a.clone().content_hash());
    }
}
