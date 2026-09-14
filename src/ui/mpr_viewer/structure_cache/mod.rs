// ---------------------------------------------------------------------------
// RT structure mesh build pipeline and boundary rendering.
//
// Each visible structure is reconstructed as a smoothed 3D triangle mesh in
// `structure_mesh.rs`. This module orchestrates the parallel rayon build,
// streams progress via mpsc, and exposes the egui drawing bridges
// (`draw_structure_overlays`, `beam_plane_boundary_segments`).
// ---------------------------------------------------------------------------

mod basis;
mod build;
mod depth_shade;
mod estimate;
mod overlay_draw;
mod raw_contour;

pub(super) use build::build_structure_slice_cache_with_progress;
pub(in crate::ui::mpr_viewer) use build::resolve_contour_sampling;
pub(super) use estimate::{
    beam_plane_boundary_segments, beam_shadow_segments, estimate_structure_voxel_volume,
    structure_z_range_mm,
};
pub(super) use overlay_draw::{OverlayHover, draw_structure_overlays};
