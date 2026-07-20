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

pub(super) struct SignedDistanceField {
    pub(super) origin: [f32; 3],
    pub(super) spacing: [f32; 3],
    pub(super) dims: [usize; 3],
    pub(super) data: Vec<f32>,
}
