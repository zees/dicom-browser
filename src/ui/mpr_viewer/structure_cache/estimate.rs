use crate::model::{Structure3D, StructureGeometry};

use super::super::structure_mesh::{
    StructureMesh, beam_shadow_outline, intersect_mesh_with_oblique_plane,
};

// ── Structure geometry estimates ─────────────────────────────────────────────

pub(in crate::ui::mpr_viewer) fn estimate_structure_voxel_volume(
    structure: &Structure3D,
    (dz, dy, dx): (f32, f32, f32),
) -> usize {
    if dz <= 0.0 || dy <= 0.0 || dx <= 0.0 {
        return 0;
    }

    // Voxel-mask structures already carry a grid: its total voxel count is the
    // reconstruction cost proxy the contour path estimates from a bounding box.
    let cg = match &structure.geometry {
        StructureGeometry::Contours(cg) => cg,
        StructureGeometry::VoxelMask(mask) => {
            let (nz, ny, nx) = mask.dims;
            return nx.saturating_mul(ny).saturating_mul(nz);
        }
    };

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut max_z = f32::NEG_INFINITY;

    for contour in &cg.contours {
        for point in contour {
            min_x = min_x.min(point[0]);
            min_y = min_y.min(point[1]);
            min_z = min_z.min(point[2]);
            max_x = max_x.max(point[0]);
            max_y = max_y.max(point[1]);
            max_z = max_z.max(point[2]);
        }
    }

    if !min_x.is_finite()
        || !min_y.is_finite()
        || !min_z.is_finite()
        || !max_x.is_finite()
        || !max_y.is_finite()
        || !max_z.is_finite()
    {
        return 0;
    }

    let sx = ((max_x - min_x) / dx).abs().ceil().max(1.0) as usize;
    let sy = ((max_y - min_y) / dy).abs().ceil().max(1.0) as usize;
    let sz = ((max_z - min_z) / dz).abs().ceil().max(1.0) as usize;
    sx.saturating_mul(sy).saturating_mul(sz)
}

pub(in crate::ui::mpr_viewer) fn structure_z_range_mm(
    structure: &Structure3D,
) -> Option<(f32, f32)> {
    match &structure.geometry {
        StructureGeometry::Contours(cg) => cg.z_range_mm(),
        StructureGeometry::VoxelMask(mask) => mask.z_range_mm(),
    }
}

// ── Beam's-eye-view oblique slice of a structure ─────────────────────────────

/// Slice the structure mesh with the beam's isocenter plane and return
/// boundary segments in beam (u, v) mm coordinates (u along `right`, v along
/// `up`, zero at `iso`).
pub(in crate::ui::mpr_viewer) fn beam_plane_boundary_segments(
    mesh: &StructureMesh,
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
) -> Vec<([f32; 2], [f32; 2])> {
    intersect_mesh_with_oblique_plane(mesh, iso, right, up)
}

/// Outline of the shadow the structure casts on the beam's isocenter plane, in
/// the same beam (u, v) mm coordinates as [`beam_plane_boundary_segments`].
///
/// Where that function cuts the structure with the plane, this one projects the
/// whole of it onto the plane along the beam — the extent an aperture has to
/// cover, which a cross-section through the isocenter does not show.
///
/// `None` means the caller set `cancelled` while the work was running: the beam
/// geometry moved on and the answer is no longer wanted.
pub(in crate::ui::mpr_viewer) fn beam_shadow_segments(
    mesh: &StructureMesh,
    iso: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    beam_dir: [f32; 3],
    sad_mm: Option<f32>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Option<Vec<([f32; 2], [f32; 2])>> {
    beam_shadow_outline(mesh, iso, right, up, beam_dir, sad_mm, cancelled)
}
