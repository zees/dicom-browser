// ---------------------------------------------------------------------------
// Internal data types — shared across all mpr_viewer sub-modules.
// ---------------------------------------------------------------------------

use std::sync::mpsc;

use egui::TextureHandle;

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
}

#[derive(Default)]
pub(super) struct PaneDirtyFlags {
    pub(super) axial: bool,
    pub(super) coronal: bool,
    pub(super) sagittal: bool,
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
