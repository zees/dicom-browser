use egui::Pos2;

use super::super::geometry::{cross3, dot3, normalize3};
use super::super::types::Plane;

// ── Screen coordinate helper ─────────────────────────────────────────────────

#[inline]
pub(super) fn map_plane_mm_to_screen(
    u_mm: f32,
    v_mm_raw: f32,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
) -> Pos2 {
    let v_mm = if v_flip { phys_h - v_mm_raw } else { v_mm_raw };
    Pos2::new(origin.x + u_mm * scale, origin.y + v_mm * scale)
}

// ── Per-viewport slicing basis ───────────────────────────────────────────────

/// The three patient-space axes a viewport slices and projects along.
///
/// Structures are stored in patient-local mm (patient LPS minus the volume
/// origin), while the base image is drawn in voxel-grid mm (`vx·dx`, `vy·dy`,
/// `vz·dz` along the IOP axes). Projecting a patient-local point onto these
/// axes — `u = dot(p, u_axis)`, `v = dot(p, v_axis)`, offset `dot(p, fixed)` —
/// lands it in the same voxel-grid mm space, so the overlay lines up with the
/// image for any axis-aligned Patient Position (HFS/FFS/HFP/FFP/decubitus).
/// For an identity IOP this reduces to the canonical patient axes.
#[derive(Clone, Copy)]
pub(super) struct PlaneBasis {
    /// Axis the slice plane is fixed along; the plane offset is `dot(p, fixed)`.
    pub fixed: [f32; 3],
    /// Screen-u (horizontal) axis.
    pub u: [f32; 3],
    /// Screen-v (vertical, before `v_flip`) axis.
    pub v: [f32; 3],
}

impl PlaneBasis {
    pub(super) fn for_plane(plane: Plane, iop: Option<[f32; 6]>) -> Self {
        let iop = iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let col_dir = normalize3([iop[0], iop[1], iop[2]]);
        let row_dir = normalize3([iop[3], iop[4], iop[5]]);
        let normal = normalize3(cross3(col_dir, row_dir));
        // Degenerate IOP (collinear direction cosines) — fall back to identity.
        let (col_dir, row_dir, normal) = if dot3(normal, normal) < 0.5 {
            ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
        } else {
            (col_dir, row_dir, normal)
        };
        match plane {
            Plane::Axial => Self {
                fixed: normal,
                u: col_dir,
                v: row_dir,
            },
            Plane::Coronal => Self {
                fixed: row_dir,
                u: col_dir,
                v: normal,
            },
            Plane::Sagittal => Self {
                fixed: col_dir,
                u: row_dir,
                v: normal,
            },
        }
    }
}

/// Project a patient-local mm point onto the viewport's in-plane axes.
#[inline]
pub(super) fn project_uv(p: [f32; 3], basis: &PlaneBasis) -> [f32; 2] {
    [dot3(p, basis.u), dot3(p, basis.v)]
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_basis_identity_matches_canonical_axes() {
        for (plane, fixed, u, v) in [
            (
                Plane::Axial,
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
            ),
            (
                Plane::Coronal,
                [0.0, 1.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
            ),
            (
                Plane::Sagittal,
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ),
        ] {
            let b = PlaneBasis::for_plane(plane, None);
            assert_eq!(b.fixed, fixed);
            assert_eq!(b.u, u);
            assert_eq!(b.v, v);
        }
    }
}
