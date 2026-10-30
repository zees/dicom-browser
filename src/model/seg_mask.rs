//! Moving a voxel mask from one frame of reference into another (plan-73 §2).
//!
//! A SEG's segments can sit in a different frame of reference than the image
//! they are shown on — a baseline's target structures are contoured on the MR,
//! its dose and canvas are the planning CT's. A Spatial Registration relates
//! the two by a rigid matrix; [`transform_rigid`] applies it to a mask.

use crate::model::matrix4::{Mat4, invert_4x4, is_identity, transform_point};
use crate::model::structures::SegMask;

/// Upper bound on a transformed mask, matching the SEG loader's own budget.
const MAX_VOXELS: usize = 64_000_000;

/// `mask`, moved by the rigid transform `m` (source coordinates → target
/// coordinates, row-major, as `ForGraph::transform_between` returns it).
///
/// The result is axis-aligned in the target frame, like every SEG mask: a grid
/// over the transformed bounding box (plus a one-voxel border), each axis at
/// the source spacing of the source axis it lines up with best. Every target
/// voxel samples the source mask at `m⁻¹ · p`, nearest neighbour — inverse
/// mapping leaves no holes under rotation, as forward splatting would.
///
/// The identity returns the mask unchanged. `None` for a singular matrix or a
/// result beyond the voxel budget.
pub fn transform_rigid(mask: &SegMask, m: &Mat4) -> Option<SegMask> {
    if is_identity(m) {
        return Some(mask.clone());
    }
    let inv = invert_4x4(m)?;
    let (nz, ny, nx) = mask.dims;
    if nz == 0 || ny == 0 || nx == 0 {
        return None;
    }
    let (dz, dy, dx) = mask.spacing;
    let src_spacing = [dx, dy, dz];
    let o = mask.origin_mm;

    // Bounding box of the transformed voxel-centre corners.
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for &k in &[0, nz - 1] {
        for &j in &[0, ny - 1] {
            for &i in &[0, nx - 1] {
                let p = [
                    o[0] + i as f32 * dx,
                    o[1] + j as f32 * dy,
                    o[2] + k as f32 * dz,
                ];
                let q = transform_point(m, p);
                for a in 0..3 {
                    lo[a] = lo[a].min(q[a]);
                    hi[a] = hi[a].max(q[a]);
                }
            }
        }
    }

    // Target axis `a` takes the spacing of the source axis whose image under
    // `m` has the largest component along `a`.
    let spacing: [f32; 3] = std::array::from_fn(|a| {
        let best = (0..3)
            .max_by(|&s, &t| m[a][s].abs().total_cmp(&m[a][t].abs()))
            .unwrap_or(a);
        src_spacing[best]
    });
    if spacing.iter().any(|&s| s <= 0.0 || !s.is_finite()) {
        return None;
    }

    const MARGIN: f32 = 1.0;
    let origin: [f32; 3] = std::array::from_fn(|a| lo[a] - MARGIN * spacing[a]);
    let dims: [usize; 3] =
        std::array::from_fn(|a| ((hi[a] - lo[a]) / spacing[a]).round() as usize + 1 + 2);
    let total = dims[0] * dims[1] * dims[2];
    if total == 0 || total > MAX_VOXELS {
        return None;
    }

    let [tx, ty, tz] = dims;
    let mut occupancy = vec![false; total];
    for k in 0..tz {
        for j in 0..ty {
            for i in 0..tx {
                let p = [
                    origin[0] + i as f32 * spacing[0],
                    origin[1] + j as f32 * spacing[1],
                    origin[2] + k as f32 * spacing[2],
                ];
                let q = transform_point(&inv, p);
                let si = ((q[0] - o[0]) / dx).round();
                let sj = ((q[1] - o[1]) / dy).round();
                let sk = ((q[2] - o[2]) / dz).round();
                if si < 0.0 || sj < 0.0 || sk < 0.0 {
                    continue;
                }
                let (si, sj, sk) = (si as usize, sj as usize, sk as usize);
                if si < nx && sj < ny && sk < nz && mask.at(sk, sj, si) {
                    occupancy[k * ty * tx + j * tx + i] = true;
                }
            }
        }
    }

    Some(SegMask {
        origin_mm: origin,
        spacing: (spacing[2], spacing[1], spacing[0]),
        dims: (tz, ty, tx),
        occupancy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::matrix4::identity4;

    /// An L-shaped 3-voxel blob in a 4×4×3 grid, 1 mm, at `origin`.
    fn blob(origin: [f32; 3]) -> SegMask {
        let (nz, ny, nx) = (3, 4, 4);
        let mut occupancy = vec![false; nz * ny * nx];
        for (z, y, x) in [(1, 1, 1), (1, 1, 2), (1, 2, 1)] {
            occupancy[z * ny * nx + y * nx + x] = true;
        }
        SegMask {
            origin_mm: origin,
            spacing: (1.0, 1.0, 1.0),
            dims: (nz, ny, nx),
            occupancy,
        }
    }

    fn count(m: &SegMask) -> usize {
        m.occupancy.iter().filter(|&&v| v).count()
    }

    /// Patient-mm centres of the occupied voxels, sorted.
    fn occupied_points(m: &SegMask) -> Vec<[i32; 3]> {
        let (nz, ny, nx) = m.dims;
        let (dz, dy, dx) = m.spacing;
        let mut out = Vec::new();
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    if m.at(z, y, x) {
                        out.push([
                            (m.origin_mm[0] + x as f32 * dx).round() as i32,
                            (m.origin_mm[1] + y as f32 * dy).round() as i32,
                            (m.origin_mm[2] + z as f32 * dz).round() as i32,
                        ]);
                    }
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn identity_returns_the_mask_unchanged() {
        let m = blob([10.0, 20.0, 30.0]);
        let t = transform_rigid(&m, &identity4()).unwrap();
        assert_eq!(t.origin_mm, m.origin_mm);
        assert_eq!(t.occupancy, m.occupancy);
    }

    #[test]
    fn a_translation_moves_every_voxel_by_it() {
        let m = blob([0.0, 0.0, 0.0]);
        let mut shift = identity4();
        shift[0][3] = 5.0;
        shift[1][3] = -3.0;
        shift[2][3] = 2.0;
        let t = transform_rigid(&m, &shift).unwrap();
        assert_eq!(count(&t), count(&m));
        let moved: Vec<[i32; 3]> = occupied_points(&m)
            .into_iter()
            .map(|p| [p[0] + 5, p[1] - 3, p[2] + 2])
            .collect();
        assert_eq!(occupied_points(&t), moved);
    }

    /// 90° about z: (x, y, z) → (−y, x, z). Same voxel count, no holes, and
    /// each voxel lands where the rotation puts it.
    #[test]
    fn a_rotation_about_z_keeps_every_voxel() {
        let m = blob([0.0, 0.0, 0.0]);
        let mut rot = identity4();
        rot[0] = [0.0, -1.0, 0.0, 0.0];
        rot[1] = [1.0, 0.0, 0.0, 0.0];
        let t = transform_rigid(&m, &rot).unwrap();
        assert_eq!(count(&t), count(&m));
        let mut rotated: Vec<[i32; 3]> = occupied_points(&m)
            .into_iter()
            .map(|p| [-p[1], p[0], p[2]])
            .collect();
        rotated.sort();
        assert_eq!(occupied_points(&t), rotated);
    }
}
