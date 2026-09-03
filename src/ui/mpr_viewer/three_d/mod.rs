// ---------------------------------------------------------------------------
// 3D surface view of the patient — skin and bone iso-surfaces from the CT
// volume plus any visible RT structure meshes. Rendered with wgpu via an
// egui_wgpu paint callback so we get a real depth buffer (necessary for the
// transparent-skin-over-opaque-bone composition).
//
// Mesh extraction runs once per volume on a background rayon thread; the
// resulting vertex/index buffers are uploaded to the GPU and re-used until
// the volume is replaced.
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

mod camera;
mod gpu;
mod iso;
// Written ahead of its only consumer: every function here lands in `iso.rs`'s
// `MrAnatomy` arm (plan-38 step 5), which does not exist yet.
#[allow(dead_code)]
mod mask;
mod shaders;

pub(super) use camera::build_view_proj;
pub(super) use gpu::{MeshUpload, ThreeDPaintCallback, ensure_renderer};
pub(super) use iso::{spawn_iso_build, structure_to_surface_with_offset};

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

    // CPU-side meshes — built lazily on a background thread.
    pub(super) skin: Option<SurfaceMesh>,
    pub(super) bone: Option<SurfaceMesh>,
    pub(super) pending: Option<mpsc::Receiver<IsoBuildResult>>,
    pub(super) build_started: bool,
    pub(super) build_failed: bool,
    /// Bumps every time the CT volume changes OR a visible RT structure mesh
    /// list changes — rendering uploads matching the current generation are
    /// cached on the GPU side.
    pub(super) generation: u64,
    /// Snapshot of the (mesh-id, visible) pairs that were uploaded last; used
    /// to detect structure visibility changes and bump `generation` so the
    /// next paint reuploads.
    pub(super) last_structures_signature: u64,
}

impl ThreeDState {
    pub(super) fn new() -> Self {
        Self {
            azimuth_deg: 30.0,
            elevation_deg: 15.0,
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
        }
    }

    /// Discard cached meshes — called when a new CT volume is loaded.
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
