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
///
/// A **sheared** stack (a gantry-tilted CT, plan-58 §7.4) also moves each
/// slice in-plane by `shear` per slice: the slice step is then
/// [`slice_step`](Self::slice_step), not along the normal, while `dz` stays
/// the distance between the planes and the slab stays along the normal.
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
    /// In-plane offset of each slice from the one below, in mm along
    /// `direction.x_axis` and `direction.y_axis`. Zero for an orthogonal
    /// stack.
    #[serde(default)]
    pub shear: [f64; 2],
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
            shear: [0.0; 2],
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
        let [dx, dy, dz] = self.spacing;
        let [sx, sy] = self.shear;
        let local = DVec3::new(ijk.x * dx + ijk.z * sx, ijk.y * dy + ijk.z * sy, ijk.z * dz);
        self.origin + self.direction * local
    }

    /// The centre of voxel `(i, j, k)` in `f32`, computed exactly as the
    /// renderer computes it, so a test there agrees with the label volume
    /// bit for bit.
    #[inline]
    pub fn center_f32(&self, i: f32, j: f32, k: f32) -> Vec3 {
        let [dx, dy, dz] = self.spacing.map(|s| s as f32);
        let [sx, sy] = self.shear.map(|s| s as f32);
        let [x, y, z] = self.axes_f32();
        self.origin.as_vec3() + x * (i * dx + k * sx) + y * (j * dy + k * sy) + z * (k * dz)
    }

    /// Fractional voxel index of a patient position.
    pub fn world_to_voxel(&self, p: DVec3) -> DVec3 {
        let [dx, dy, dz] = self.spacing;
        let [sx, sy] = self.shear;
        let local = self.direction.transpose() * (p - self.origin);
        let k = local.z / dz;
        DVec3::new((local.x - k * sx) / dx, (local.y - k * sy) / dy, k)
    }

    /// Patient-space step from one slice to the next: `dz` along the normal
    /// plus the shear in-plane.
    pub fn slice_step(&self) -> DVec3 {
        let [sx, sy] = self.shear;
        self.direction * DVec3::new(sx, sy, self.spacing[2])
    }

    /// Whether slices step in-plane as well as along the normal.
    pub fn is_sheared(&self) -> bool {
        self.shear != [0.0; 2]
    }

    /// Axis directions as `f32` vectors, for the sampling hot loop.
    pub fn axes_f32(&self) -> [Vec3; 3] {
        [
            self.direction.x_axis.as_vec3(),
            self.direction.y_axis.as_vec3(),
            self.direction.z_axis.as_vec3(),
        ]
    }

    /// Whether the axes are the patient axes (within rounding) and the stack
    /// is not sheared.
    pub fn is_axis_aligned(&self) -> bool {
        self.direction.abs_diff_eq(DMat3::IDENTITY, 1e-9) && !self.is_sheared()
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
        if self.shear.iter().any(|s| !s.is_finite()) {
            return Err(format!("bad shear {:?}", self.shear));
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
        // Only when present, so an orthogonal grid hashes as it always did.
        if self.is_sheared() {
            self.shear.iter().for_each(|s| eat(s.to_bits()));
        }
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
            shear: [0.0; 2],
        }
    }

    /// A gantry-tilted stack: planes tilted 20° about L–R, slices 2.5 mm
    /// apart along S–I.
    fn sheared() -> Grid {
        let tilt = 20f64.to_radians();
        let feed = 2.5;
        Grid {
            dims: [10, 12, 14],
            spacing: [0.5, 0.75, feed * tilt.cos()],
            origin: DVec3::new(-30.0, 12.0, 4.0),
            direction: DMat3::from_rotation_x(tilt),
            slab_thickness_mm: feed,
            shear: [0.0, feed * tilt.sin()],
        }
    }

    #[test]
    fn index_world_round_trip() {
        for g in [
            Grid::axis_aligned([4, 5, 6], [1.0, 2.0, 3.0], DVec3::new(1.0, 2.0, 3.0)),
            oblique(),
            sheared(),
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

    /// Plan-58 §7.4: a sheared stack steps along S–I (the table feed) while
    /// its planes stay tilted; `dz` is the distance between the planes.
    #[test]
    fn sheared_slices_step_along_the_table() {
        let g = sheared();
        assert!(g.is_sheared() && !g.is_axis_aligned());
        let step = g.slice_step();
        assert!(step.abs_diff_eq(DVec3::new(0.0, 0.0, 2.5), 1e-12), "{step}");
        let a = g.voxel_to_world(DVec3::new(3.0, 4.0, 5.0));
        let b = g.voxel_to_world(DVec3::new(3.0, 4.0, 6.0));
        assert!((b - a).abs_diff_eq(step, 1e-12));
        // The planes are dz apart along their normal.
        let n = g.direction.z_axis;
        assert!(((b - a).dot(n) - g.spacing[2]).abs() < 1e-12);
        // In-plane moves stay in the plane.
        let c = g.voxel_to_world(DVec3::new(4.0, 5.0, 5.0));
        assert!((c - a).dot(n).abs() < 1e-12);
        // An orthogonal grid hashes as before the shear existed; a sheared
        // one differs.
        let mut flat = g.clone();
        flat.shear = [0.0; 2];
        assert_ne!(flat.content_hash(), g.content_hash());
        let json = serde_json::to_string(&flat)
            .unwrap()
            .replace(",\"shear\":[0.0,0.0]", "");
        assert!(!json.contains("shear"));
        assert_eq!(serde_json::from_str::<Grid>(&json).unwrap(), flat);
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
