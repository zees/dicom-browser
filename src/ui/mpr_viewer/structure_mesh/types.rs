// Core mesh / BVH / SDF data types shared across the structure-mesh pipeline.

#[derive(Clone)]
pub(in crate::ui::mpr_viewer) struct StructureMesh {
    pub(in crate::ui::mpr_viewer) vertices: Vec<[f32; 3]>,
    pub(in crate::ui::mpr_viewer) triangles: Vec<[u32; 3]>,
    pub(super) aabb_min: [f32; 3],
    pub(super) aabb_max: [f32; 3],
    pub(super) bvh: TriangleBvh,
    /// Closed-surface volume in mm³ (signed-tetrahedron sum).
    pub(in crate::ui::mpr_viewer) voxel_mm3: f32,
}

impl StructureMesh {
    /// World-space (MPR-local mm) axis-aligned bounds of the mesh.
    pub(in crate::ui::mpr_viewer) fn aabb(&self) -> ([f32; 3], [f32; 3]) {
        (self.aabb_min, self.aabb_max)
    }
}

#[derive(Clone)]
pub(super) struct TriangleBvh {
    pub(super) nodes: Vec<BvhNode>,
    /// Triangle indices into `StructureMesh::triangles`, grouped per leaf node.
    pub(super) tri_indices: Vec<u32>,
}

#[derive(Clone, Copy)]
pub(super) struct BvhNode {
    pub(super) aabb_min: [f32; 3],
    pub(super) aabb_max: [f32; 3],
    /// Internal: `left`/`right` are child node indices (≥ 0).
    /// Leaf: `left = !start`, `right = !end` — both negative, range
    /// `[start, end)` in `TriangleBvh::tri_indices`.
    pub(super) left: i32,
    pub(super) right: i32,
}

/// Orthonormal frame of a tilted contour stack: `u`, `v` span the contour
/// plane and `w = u × v` is the stack normal. Grid coordinates in a
/// `SignedDistanceField` carrying `Some(frame)` are projections onto these
/// axes, so a grid point `[a, b, c]` maps to world mm `a·u + b·v + c·w`.
#[derive(Clone, Copy)]
pub(super) struct StackFrame {
    pub(super) u: [f32; 3],
    pub(super) v: [f32; 3],
    pub(super) w: [f32; 3],
}

pub(super) struct SignedDistanceField {
    pub(super) origin: [f32; 3],
    pub(super) spacing: [f32; 3],
    pub(super) dims: [usize; 3],
    pub(super) data: Vec<f32>,
    /// `None` ⇒ world-axis-aligned grid (contours assumed axial — the existing
    /// fast path). `Some(frame)` ⇒ grid built in the tilted stack's own frame;
    /// mesh vertices are rotated back to volume-local mm after marching.
    pub(super) frame: Option<StackFrame>,
}
