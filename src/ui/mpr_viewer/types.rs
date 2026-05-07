// ---------------------------------------------------------------------------
// Internal data types — shared across all mpr_viewer sub-modules.
// ---------------------------------------------------------------------------

use std::sync::mpsc;

use egui::{ColorImage, TextureHandle};

use crate::model::SamplingGeometry;

// ── Plane ────────────────────────────────────────────────────────────────────

/// Which anatomical plane a viewport renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plane {
    /// XY plane — scroll changes Z.  Drag changes X + Y.
    Axial,
    /// XZ plane — scroll changes Y.  Drag changes X + Z.
    Coronal,
    /// YZ plane — scroll changes X.  Drag changes Y + Z.
    Sagittal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InfoPaneKind {
    RoiTable,
    DoseWash,
    Markers,
    Registration,
    Bev,
    Dvh,
    MlcView,
}

#[derive(Default)]
pub(super) struct PaneDirtyFlags {
    pub(super) axial: bool,
    pub(super) coronal: bool,
    pub(super) sagittal: bool,
}

pub(super) struct BevRenderMsg {
    pub(super) image: ColorImage,
    pub(super) extent_mm: f32,
}

pub(super) struct BevState {
    pub(super) active_beam: usize,
    pub(super) active_control_point: usize,
    pub(super) requested_size_px: usize,
    pub(super) base_extent_mm: f32,
    pub(super) extent_mm: f32,
    pub(super) zoom: f32,
    pub(super) window_center: f64,
    pub(super) window_width: f64,
    pub(super) tex: Option<TextureHandle>,
    pub(super) dirty: bool,
    pub(super) pending: Option<mpsc::Receiver<BevRenderMsg>>,
    pub(super) mlc_view_zoom: f32,
    /// Oblique CT slice at the beam isocenter plane (background for MLC view).
    pub(super) beam_plane_tex: Option<TextureHandle>,
    pub(super) beam_plane_pending: Option<mpsc::Receiver<BevRenderMsg>>,
    pub(super) beam_plane_dirty: bool,
    pub(super) beam_plane_size_px: usize,
    pub(super) beam_plane_extent_mm: f32,
}

impl BevState {
    pub(super) fn new() -> Self {
        Self {
            active_beam: 0,
            active_control_point: 0,
            requested_size_px: 0,
            base_extent_mm: 150.0,
            extent_mm: 150.0,
            zoom: 1.5,
            window_center: 40.0,
            window_width: 400.0,
            tex: None,
            dirty: true,
            pending: None,
            mlc_view_zoom: 1.0,
            beam_plane_tex: None,
            beam_plane_pending: None,
            beam_plane_dirty: true,
            beam_plane_size_px: 0,
            beam_plane_extent_mm: 0.0,
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.dirty = true;
        self.beam_plane_dirty = true;
    }

    pub(super) fn reset(&mut self) {
        self.active_beam = 0;
        self.active_control_point = 0;
        self.requested_size_px = 0;
        self.base_extent_mm = 150.0;
        self.extent_mm = 150.0;
        self.zoom = 1.5;
        self.window_center = 40.0;
        self.window_width = 400.0;
        self.tex = None;
        self.dirty = true;
        self.pending = None;
        self.mlc_view_zoom = 1.0;
        self.beam_plane_tex = None;
        self.beam_plane_pending = None;
        self.beam_plane_dirty = true;
        self.beam_plane_size_px = 0;
        self.beam_plane_extent_mm = 0.0;
    }
}

impl PaneDirtyFlags {
    pub(super) fn mark_all(&mut self) {
        self.axial = true;
        self.coronal = true;
        self.sagittal = true;
    }
}

// ── ViewportState ────────────────────────────────────────────────────────────

pub(super) struct ViewportState {
    pub(super) plane:   Plane,
    pub(super) tex:     Option<TextureHandle>,
    /// Set when a new slice image is needed.  Cleared once a background task
    /// is scheduled so we don't spawn duplicate tasks.
    pub(super) dirty:   bool,
    /// Receives the `ColorImage` produced by the background extraction task.
    /// The stale `tex` is kept visible until the new image arrives.
    pub(super) pending: Option<mpsc::Receiver<egui::ColorImage>>,
}

impl ViewportState {
    pub(super) fn new(plane: Plane) -> Self {
        Self { plane, tex: None, dirty: true, pending: None }
    }

    pub(super) fn invalidate(&mut self) {
        // Keep the existing texture visible while the new one is computing.
        // Do NOT cancel the in-flight task: if we drop the receiver every frame
        // (e.g. while the user drags continuously), the task never completes and
        // no texture ever updates.  Instead we let the task finish, upload its
        // result (possibly slightly stale), and then immediately re-schedule if
        // the dirty flag is still set.
        self.dirty = true;
    }

    /// Cancel any in-flight background task and clear the texture.
    /// Called only when the underlying volume is replaced.
    pub(super) fn reset(&mut self) {
        self.tex     = None;
        self.dirty   = true;
        self.pending = None;
    }
}

// ── Structure cache types ────────────────────────────────────────────────────

pub(super) struct StructureMaskCache {
    pub(super) dims: (usize, usize, usize), // (nz, ny, nx)
    pub(super) spacing: (f32, f32, f32),    // (dz, dy, dx)
    pub(super) per_structure: Vec<Option<StructureOccupancy>>,
}

#[derive(Clone)]
pub(super) struct ResolvedContourSampling {
    pub(super) contour_index: usize,
    pub(super) points_mm: Vec<[f32; 3]>,
    pub(super) geometry: SamplingGeometry,
    pub(super) plane_offset_mm: f32,
}

#[derive(Clone, Copy)]
pub(super) struct StructureNativeLattice {
    pub(super) image_orientation: [f32; 6],
    pub(super) image_position: [f32; 3],
    pub(super) pixel_spacing: (f32, f32),
    pub(super) slice_spacing: f32,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(super) struct TargetCacheLattice {
    pub(super) dims: (usize, usize, usize),
    pub(super) spacing: (f32, f32, f32),
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(super) struct NativeOccupancyShape {
    pub(super) slice_start: i32,
    pub(super) row_start: i32,
    pub(super) col_start: i32,
    pub(super) slices: usize,
    pub(super) rows: usize,
    pub(super) cols: usize,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(super) enum OccupancyLattice {
    Native(StructureNativeLattice, NativeOccupancyShape),
    Target(TargetCacheLattice),
}

#[derive(Clone)]
pub(super) struct StructureOccupancy {
    pub(super) lattice: OccupancyLattice,
    pub(super) filled_cells: Vec<u8>,
    pub(super) voxel_mm3: f32,
}

#[derive(Clone, Copy)]
pub(super) struct ContourPlaneFrame {
    pub(super) iop: [f32; 6],
    pub(super) ipp: [f32; 3],
    pub(super) row_dir: [f32; 3],
    pub(super) col_dir: [f32; 3],
    pub(super) normal: [f32; 3],
    pub(super) ps_row: f32,
    pub(super) ps_col: f32,
    pub(super) contour_offset_mm: f32,
}

pub(super) const DEFER_LARGE_ROI_VOXEL_THRESHOLD: usize = 2_000_000;

pub(super) enum StructureBuildMsg {
    Progress {
        generation: u64,
        done: usize,
        total: usize,
    },
    RoiReady {
        generation: u64,
        index: usize,
        occupancy: StructureOccupancy,
    },
    Done {
        generation: u64,
    },
}
