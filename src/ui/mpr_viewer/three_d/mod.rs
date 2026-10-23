// ---------------------------------------------------------------------------
// 3D surface view of the patient — skin and bone iso-surfaces from the image
// volume plus any visible RT structure meshes. Rendered with wgpu via an
// egui_wgpu paint callback so we get a real depth buffer (necessary for the
// transparent-skin-over-opaque-bone composition).
//
// Mesh extraction runs once per volume on a background rayon thread; the
// resulting vertex/index buffers are uploaded to the GPU and re-used until
// the volume is replaced.
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};

use crate::model::deface::DefaceSpec;

use super::structure_mesh::StructureMesh;

mod camera;
mod gpu;
mod iso;
mod isodose;
mod mask;
mod mesher;
mod mr_surface;
mod shaders;

pub(super) use camera::{DEFAULT_AZIMUTH_DEG, DEFAULT_ELEVATION_DEG, build_view_proj};
pub(super) use gpu::{MeshUpload, ThreeDPaintCallback, ensure_renderer};
pub(super) use iso::spawn_iso_build;
pub(super) use isodose::{IsodoseBuildResult, IsodoseShell, spawn_isodose_build};
pub(super) use mesher::structure_to_surface_with_offset;

/// Monotonic, process-wide source of generation IDs. Used so every
/// `MprViewer` (and every successive build inside one) gets a value that's
/// distinct from every other one, ensuring the shared GPU cache always
/// detects a real change. Per-viewer counters collide when two tabs both
/// reach `generation == 1` and the cache then assumes its data is current.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Allocate the next globally-unique generation ID.
pub(super) fn fresh_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

// ── Public state owned by MprViewer ──────────────────────────────────────────

pub(super) struct ThreeDState {
    // Camera (orbit around `target`, distance `radius`).
    pub(super) azimuth_deg: f32,
    pub(super) elevation_deg: f32,
    pub(super) radius: f32,
    pub(super) target: [f32; 3],
    /// Initial radius set on first build (used to clamp zoom).
    pub(super) base_radius: f32,

    // CPU-side meshes — built lazily on a background thread. Shared, so the
    // per-frame upload snapshot is a pointer copy, not a mesh copy.
    pub(super) skin: Option<Arc<SurfaceMesh>>,
    pub(super) bone: Option<Arc<SurfaceMesh>>,
    pub(super) pending: Option<mpsc::Receiver<IsoBuildResult>>,
    pub(super) build_started: bool,
    pub(super) build_failed: bool,
    /// Bumps every time the image volume changes OR a visible RT structure mesh
    /// list changes — rendering uploads matching the current generation are
    /// cached on the GPU side.
    pub(super) generation: u64,
    /// Snapshot of the (mesh-id, visible) pairs that were uploaded last; used
    /// to detect structure visibility changes and bump `generation` so the
    /// next paint reuploads.
    pub(super) last_structures_signature: u64,
    /// Structure surfaces as last converted for upload, by structure index:
    /// the mask-cache mesh each came from and its surface. The conversion
    /// (normals, origin shift, defacing cut) is linear in the mesh, so it
    /// reruns only for a mesh that changed, never per frame.
    pub(super) structure_surfaces: Vec<Option<(Arc<StructureMesh>, Arc<SurfaceMesh>)>>,
    /// The volume origin and defacing cut `structure_surfaces` were made
    /// with; a change discards them all.
    pub(super) structure_surfaces_key: Option<([f32; 3], Option<DefaceSpec>)>,

    // Isodose shells — built lazily, and only while the toggle is on.
    /// Meshed dose levels, ascending by `level_gy`. Colours are *not* stored
    /// here: they are resolved from the current dose stops at upload time, so
    /// recolouring a stop never re-meshes.
    pub(super) isodose: Vec<IsodoseShell>,
    pub(super) isodose_pending: Option<mpsc::Receiver<IsodoseBuildResult>>,
    /// Geometry signature the cached shells were built for — the dose grid's
    /// identity plus the level list. A mismatch (new dose selection, a moved
    /// stop, a changed display floor) is what triggers a rebuild, so no
    /// explicit invalidation has to be sprinkled through the dose paths.
    /// Colours are excluded on purpose.
    pub(super) isodose_signature: u64,
}

impl ThreeDState {
    pub(super) fn new() -> Self {
        Self {
            azimuth_deg: DEFAULT_AZIMUTH_DEG,
            elevation_deg: DEFAULT_ELEVATION_DEG,
            radius: 600.0,
            target: [0.0, 0.0, 0.0],
            base_radius: 600.0,
            skin: None,
            bone: None,
            pending: None,
            build_started: false,
            build_failed: false,
            generation: fresh_generation(),
            last_structures_signature: 0,
            structure_surfaces: Vec::new(),
            structure_surfaces_key: None,
            isodose: Vec::new(),
            isodose_pending: None,
            isodose_signature: 0,
        }
    }

    /// Discard cached meshes — called when a new image volume is loaded.
    pub(super) fn invalidate(&mut self) {
        self.skin = None;
        self.bone = None;
        self.pending = None;
        self.build_started = false;
        self.build_failed = false;
        // Pull a fresh globally-unique generation — wrapping the previous
        // value is not enough because multiple `MprViewer` instances share
        // the same GPU cache, and two of them could end up with the same
        // counter (e.g. both at 1 after their first build).
        self.generation = fresh_generation();
        self.last_structures_signature = 0;
        self.structure_surfaces = Vec::new();
        self.structure_surfaces_key = None;
        self.isodose = Vec::new();
        self.isodose_pending = None;
        self.isodose_signature = 0;
    }
}

#[derive(Clone)]
pub(super) struct SurfaceMesh {
    /// Patient-LPS millimetres.
    pub(super) vertices: Vec<[f32; 3]>,
    pub(super) normals: Vec<[f32; 3]>,
    pub(super) indices: Vec<u32>,
}

pub(super) struct IsoBuildResult {
    pub(super) skin: Option<SurfaceMesh>,
    pub(super) bone: Option<SurfaceMesh>,
    pub(super) generation: u64,
    pub(super) center_mm: [f32; 3],
    pub(super) radius_mm: f32,
}
