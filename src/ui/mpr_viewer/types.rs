// ---------------------------------------------------------------------------
// Internal data types — shared across all mpr_viewer sub-modules.
// ---------------------------------------------------------------------------

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};

use egui::{ColorImage, TextureHandle};

use super::dose_layer::DoseLayerState;
use crate::config::{ContourCapture, ContourDisplay};
use crate::model::SamplingGeometry;

/// The raw/smoothed contour-overlay knobs, bundled so the many-argument
/// `draw_structure_overlays` doesn't grow one parameter per setting.
#[derive(Clone, Copy)]
pub(super) struct ContourViewSettings {
    pub(super) display: ContourDisplay,
    /// Draw dots at recorded points / crossings (raw mode only).
    pub(super) show_vertices: bool,
    /// Raw-mode axial capture-range mode.
    pub(super) capture: ContourCapture,
    /// Custom capture half-width (mm), used when `capture == Custom`.
    pub(super) capture_mm: f32,
}

/// A raw-mode contour vertex under the cursor: `(structure index, the recorded
/// point in patient-local mm)`. Propagated across the ACS viewports so the same
/// point is ringed wherever it falls within the shown slice.
pub(super) type HoveredVertex = (usize, [f32; 3]);

// ── Plane ────────────────────────────────────────────────────────────────────

/// Which **voxel-grid** axis a viewport slices along.
///
/// The names are historical and describe a head-first-supine transversal
/// acquisition only: `Axial` is the acquisition plane (fixed axis = slice
/// normal), `Coronal` and `Sagittal` are the reformats along `row_dir` and
/// `col_dir`. On a sagittal scan or under gantry tilt they are *not* the
/// anatomical planes they name — see `viewport_render::labels::plane_title`,
/// which is what the UI displays (and which says "Transversal", not "Axial").
///
/// The variant is an identity: viewport index, dirty flags, maximized quadrant,
/// the persisted workspace keys and the mask/DVH caches all key off it. Renaming
/// or reordering means updating every one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plane {
    /// XY plane — scroll changes Z.  Drag changes X + Y.
    Axial,
    /// XZ plane — scroll changes Y.  Drag changes X + Z.
    Coronal,
    /// YZ plane — scroll changes X.  Drag changes Y + Z.
    Sagittal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum InfoPaneKind {
    RoiTable,
    DoseWash,
    Markers,
    Images,
    Registration,
    Dvh,
    MlcView,
    ThreeD,
}

/// Which of the four MPR-panel quadrants is currently maximized to cover all
/// four slots. `None` (the default) means the standard 2×2 layout is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MaximizedQuadrant {
    Axial,
    Coronal,
    Sagittal,
    InfoPane,
}

/// What an edit-mode left-drag does to the secondary image set of a
/// registration, decided by where in the viewport the drag starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RegEditGesture {
    /// Shift it within the viewport plane.
    Translate,
    /// Rotate it about the viewport's normal through the crosshair.
    Rotate,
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

/// What the MLC view draws behind the aperture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MlcBackground {
    /// The reconstructed oblique image in the beam's isocenter plane (plus the
    /// dose wash), with the structures cut by that same plane.
    Image,
    /// No image at all: every visible ROI drawn as the shadow it casts on the
    /// isocenter plane, which is the outline the aperture is judged against.
    RoiProjection,
}

/// Line segments in a 2D plane's own mm coordinates — what slicing or
/// projecting a structure mesh against a plane produces.
pub(super) type PlaneSegments = Vec<([f32; 2], [f32; 2])>;

/// Per-structure beam's-eye shadows, cached for one beam geometry.
///
/// Keyed by [`ShadowKey`] and indexed by **structure index**, which is identity
/// — the entries are grown and addressed by that index, never reordered or
/// filtered. `None` means "not computed yet"; a structure whose shadow is
/// genuinely empty stores `Some(vec![])`, so it is not recomputed.
pub(super) struct RoiShadowCache {
    pub(super) key: ShadowKey,
    /// Outlines for `key`, filled in by the worker as each one lands.
    pub(super) per_structure: Vec<Option<PlaneSegments>>,
    /// Outlines from the geometry this cache replaced, kept as a stand-in for
    /// the entries not yet recomputed. Projecting a structure takes long enough
    /// to see, and dropping the old outline meanwhile made the ROIs blink out of
    /// the picture on every control point. Same indexing; emptied whenever the
    /// structures themselves change, since then the old outlines belong to
    /// something else.
    pub(super) previous: Vec<Option<PlaneSegments>>,
    /// The worker projecting `key`. Dropping it closes the channel the worker
    /// sends on, but a worker only notices that between structures — see
    /// [`Self::cancel`] for how one is actually stopped.
    pub(super) pending: Option<mpsc::Receiver<RoiShadowMsg>>,
    /// Set when the job for a superseded geometry should give up. The worker
    /// polls it every few milliseconds' worth of triangles, so the pool is free
    /// for the replacement job almost at once rather than after the old one has
    /// ground through a body contour nobody is waiting for any more.
    pub(super) cancel: Arc<AtomicBool>,
}

/// One structure's finished shadow, on its way back from the worker.
pub(super) struct RoiShadowMsg {
    /// Structure index — identity, see [`RoiShadowCache`].
    pub(super) index: usize,
    pub(super) segments: PlaneSegments,
}

/// The beam geometry a [`RoiShadowCache`] was built for. Compared by the raw
/// float bits: the projection is recomputed deterministically each frame, so
/// exact equality is the right test — anything else would recompute forever.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ShadowKey {
    pub(super) mask_generation: u64,
    /// The lattice the meshes were reconstructed on. A new volume replaces every
    /// mesh without necessarily bumping the generation, and the shadows must go
    /// with them.
    pub(super) mask_dims: (usize, usize, usize),
    pub(super) mask_spacing: [u32; 3],
    pub(super) structure_count: usize,
    pub(super) iso: [u32; 3],
    pub(super) right: [u32; 3],
    pub(super) up: [u32; 3],
    pub(super) beam_dir: [u32; 3],
    /// Source-axis distance bits, or `0` when the plan states none (parallel
    /// projection).
    pub(super) sad: u32,
}

impl ShadowKey {
    /// Whether both keys describe the same set of reconstructed structures, and
    /// so differ only in where the beam is pointing. Outlines may stand in for
    /// each other across such a change, and only such a change.
    pub(super) fn same_structures(&self, other: &Self) -> bool {
        self.mask_generation == other.mask_generation
            && self.mask_dims == other.mask_dims
            && self.mask_spacing == other.mask_spacing
            && self.structure_count == other.structure_count
    }
}

pub(super) struct BevState {
    pub(super) active_beam: usize,
    pub(super) active_control_point: usize,
    pub(super) window_center: f64,
    pub(super) window_width: f64,
    pub(super) mlc_view_zoom: f32,
    /// Draw every leaf at its full length, the way the standalone MLC viewer
    /// does, instead of fading out only the leaves that move during the beam.
    pub(super) mlc_full_leaves: bool,
    /// What the MLC view draws behind the aperture.
    pub(super) mlc_background: MlcBackground,
    /// Shadows for [`MlcBackground::RoiProjection`]; `None` until that mode is
    /// switched on, and dropped whenever the beam geometry changes.
    pub(super) mlc_roi_shadows: Option<RoiShadowCache>,
    /// Oblique CT slice at the beam isocenter plane (background for MLC view).
    pub(super) beam_plane_tex: Option<TextureHandle>,
    pub(super) beam_plane_pending: Option<mpsc::Receiver<BevRenderMsg>>,
    pub(super) beam_plane_dirty: bool,
    pub(super) beam_plane_size_px: usize,
    pub(super) beam_plane_extent_mm: f32,
    /// Signature of the dose overlay baked into `beam_plane_tex`; used to
    /// re-render the beam-plane slice when the dose wash changes (show/hide,
    /// alpha, display range, or the underlying dose volume).
    pub(super) beam_plane_dose_sig: u64,
    /// Uploaded RT Image textures for the ROI mode, by SOP UID (plan-53).
    pub(super) rt_image_tex: std::collections::HashMap<String, TextureHandle>,
}

impl BevState {
    pub(super) fn new() -> Self {
        Self {
            active_beam: 0,
            active_control_point: 0,
            window_center: 40.0,
            window_width: 400.0,
            mlc_view_zoom: 1.0,
            mlc_full_leaves: false,
            mlc_background: MlcBackground::Image,
            mlc_roi_shadows: None,
            beam_plane_tex: None,
            beam_plane_pending: None,
            beam_plane_dirty: true,
            beam_plane_size_px: 0,
            beam_plane_extent_mm: 0.0,
            beam_plane_dose_sig: 0,
            rt_image_tex: std::collections::HashMap::new(),
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.beam_plane_dirty = true;
    }

    pub(super) fn reset(&mut self) {
        self.active_beam = 0;
        self.active_control_point = 0;
        self.window_center = 40.0;
        self.window_width = 400.0;
        self.mlc_view_zoom = 1.0;
        self.mlc_full_leaves = false;
        self.mlc_background = MlcBackground::Image;
        self.mlc_roi_shadows = None;
        self.beam_plane_tex = None;
        self.beam_plane_pending = None;
        self.beam_plane_dirty = true;
        self.beam_plane_size_px = 0;
        self.beam_plane_extent_mm = 0.0;
        self.beam_plane_dose_sig = 0;
        self.rt_image_tex.clear();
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
    pub(super) plane: Plane,
    pub(super) tex: Option<TextureHandle>,
    /// Set when a new slice image is needed.  Cleared once a background task
    /// is scheduled so we don't spawn duplicate tasks.
    pub(super) dirty: bool,
    /// Receives the `ColorImage` produced by the background extraction task.
    /// The stale `tex` is kept visible until the new image arrives.
    pub(super) pending: Option<mpsc::Receiver<egui::ColorImage>>,
    /// The dose wash, drawn over `tex` as its own screen-resolution layer.
    pub(super) dose_layer: DoseLayerState,
}

impl ViewportState {
    pub(super) fn new(plane: Plane) -> Self {
        Self {
            plane,
            tex: None,
            dirty: true,
            pending: None,
            dose_layer: DoseLayerState::default(),
        }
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
        self.tex = None;
        self.dirty = true;
        self.pending = None;
        self.dose_layer = DoseLayerState::default();
    }
}

// ── Structure cache types ────────────────────────────────────────────────────

use super::structure_mesh::StructureMesh;

pub(super) struct StructureMaskCache {
    pub(super) dims: (usize, usize, usize), // (nz, ny, nx)
    /// `(finest dz, dy, dx)` the meshes were built at — a resolution, never a
    /// position (`VolumeGeometry::resolution_hint_mm`).
    pub(super) resolution_mm: (f32, f32, f32),
    pub(super) per_structure: Vec<Option<Arc<StructureMesh>>>,
}

#[derive(Clone)]
pub(super) struct ResolvedContourSampling {
    #[allow(dead_code)]
    pub(super) contour_index: usize,
    pub(super) points_mm: Vec<[f32; 3]>,
    #[allow(dead_code)]
    pub(super) geometry: SamplingGeometry,
    #[allow(dead_code)]
    pub(super) plane_offset_mm: f32,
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
        mesh: StructureMesh,
    },
    Done {
        generation: u64,
    },
}

// ---------------------------------------------------------------------------
// Public types used by callers of MprViewer
// ---------------------------------------------------------------------------

/// Distinguishes user-placed markers from plan-derived ones (isocenters and
/// COORDINATES dose reference points). Only `UserDefined` markers are deletable.
#[derive(Clone)]
pub enum MarkerKind {
    /// A point placed by double-click; `label` is user-editable in the
    /// Geometry pane (empty falls back to a generic description).
    UserDefined { label: String },
    /// 1-based isocenter index (plan may have more than one unique isocenter).
    Isocenter(usize),
    /// A plan dose reference of structure type COORDINATES, identified by its
    /// Dose Reference Number and (possibly empty) description.
    DoseReference {
        number: i32,
        description: String,
        /// Dose the plan accumulates at this reference, Gy — as shown by the
        /// DoseReference Viewer, not sampled from an RTDOSE grid.
        calculated_dose_gy: Option<f32>,
    },
}

impl MarkerKind {
    /// Label shown in the Geometry pane's Description column.
    pub fn description(&self) -> String {
        match self {
            MarkerKind::UserDefined { label } if label.trim().is_empty() => {
                "user-defined".to_owned()
            }
            MarkerKind::UserDefined { label } => label.clone(),
            MarkerKind::Isocenter(n) => format!("Isocenter {n}"),
            MarkerKind::DoseReference {
                number,
                description,
                ..
            } => {
                if description.is_empty() {
                    format!("Dose ref {number}")
                } else {
                    format!("Dose ref {number}: {description}")
                }
            }
        }
    }

    /// The plan's calculated dose at this marker, Gy — dose references only.
    pub fn calculated_dose_gy(&self) -> Option<f32> {
        match self {
            MarkerKind::DoseReference {
                calculated_dose_gy, ..
            } => *calculated_dose_gy,
            _ => None,
        }
    }

    /// Plan-derived markers are immutable; only user-placed points can be removed.
    pub fn is_deletable(&self) -> bool {
        matches!(self, MarkerKind::UserDefined { .. })
    }

    /// The editable label of a user-placed point; `None` for plan-derived markers.
    pub fn user_label_mut(&mut self) -> Option<&mut String> {
        match self {
            MarkerKind::UserDefined { label } => Some(label),
            _ => None,
        }
    }
}

/// First `"Point N"` label (N ≥ 1) not already used by a marker, so a freshly
/// placed point gets a readable, unique default name.
pub(super) fn next_point_label(markers: &[PointMarker]) -> String {
    let taken = |name: &str| {
        markers
            .iter()
            .any(|m| matches!(&m.kind, MarkerKind::UserDefined { label } if label == name))
    };
    (1..)
        .map(|n| format!("Point {n}"))
        .find(|name| !taken(name))
        .expect("unbounded range always yields a free label")
}

#[cfg(test)]
mod marker_label_tests {
    use super::*;

    fn user(label: &str) -> PointMarker {
        PointMarker {
            x_mm: 0.0,
            y_mm: 0.0,
            z_mm: 0.0,
            hu: 0.0,
            dose_gy: None,
            kind: MarkerKind::UserDefined {
                label: label.to_owned(),
            },
        }
    }

    #[test]
    fn next_point_label_fills_first_gap() {
        assert_eq!(next_point_label(&[]), "Point 1");
        assert_eq!(
            next_point_label(&[user("Point 1"), user("Point 3")]),
            "Point 2"
        );
        assert_eq!(
            next_point_label(&[user("Apex"), user("Point 1")]),
            "Point 2"
        );
    }

    #[test]
    fn empty_label_falls_back_to_generic_description() {
        assert_eq!(user("  ").kind.description(), "user-defined");
        assert_eq!(user("Apex").kind.description(), "Apex");
    }
}

/// Patient demographics shown in the MPR info pane.
#[derive(Clone, Debug, Default)]
pub struct PatientInfo {
    pub name: String,
    pub id: String,
    /// Raw DICOM date string (YYYYMMDD).
    pub birth_date: String,
    pub sex: String,
}

/// Summary label and date/time derived from the RT bundle that seeded this viewer.
/// Displayed in the sidebar below the patient demographics (Plan / Date rows).
#[derive(Clone, Debug)]
pub struct RtBundleDisplayInfo {
    /// Plan label, structure-set label, or dose comment — whichever applies.
    pub label: String,
    /// Raw DICOM DA string (YYYYMMDD), empty when not applicable.
    pub date: String,
    /// Raw DICOM TM string (HHMMSS…), empty when not applicable.
    pub time: String,
}

/// Dose selection state for an RT bundle with more than one RTDOSE instance.
/// The displayed dose is either one of `available` or a voxel-wise sum of the
/// selected subset (computed on a worker, swapped in as the single overlay).
pub struct RtDoseSelection {
    /// All doses of the bundle, in worker order (stable; never reordered —
    /// `shown`/`staged` are parallel to this Vec).
    pub available: Vec<crate::model::RtDoseInfo>,
    /// Parallel to `available` — doses currently displayed. All-false while an
    /// ambiguous (overlapping PLAN doses) bundle awaits a user decision.
    pub shown: Vec<bool>,
    /// Parallel to `available` — checkbox staging inside the dialog.
    pub staged: Vec<bool>,
    /// Topology of the bundle's PLAN doses (computed once at tab open).
    pub topology: crate::model::PlanDoseTopology,
    pub dialog_open: bool,
    /// Set while the worker (re)computes the displayed dose.
    pub loading: bool,
    /// True when the tab was opened dose-only: the dose is the primary MPR
    /// volume rather than an overlay over CT.
    pub as_primary: bool,
    /// Indices into `available` staged for application; drained by tabs.rs.
    pub pending_apply: Option<Vec<usize>>,
}

impl RtDoseSelection {
    /// One-line description of what is currently displayed, shared by the
    /// sidebar row and the Dose pane.
    pub fn shown_summary(&self) -> String {
        let shown: Vec<&crate::model::RtDoseInfo> = self
            .available
            .iter()
            .zip(&self.shown)
            .filter(|&(_, &s)| s)
            .map(|(d, _)| d)
            .collect();
        match shown.len() {
            0 => "— selection required".to_owned(),
            1 => shown[0].selection_label(),
            n if self.topology == crate::model::PlanDoseTopology::DisjointTiles
                && shown.iter().all(|d| d.is_plan_family()) =>
            {
                format!("Σ Composite of {n} dose tiles")
            }
            n => format!("Σ Sum of {n} doses"),
        }
    }

    /// Labels of the currently shown doses (hover text for the `Σ` summary).
    pub fn shown_labels(&self) -> Vec<String> {
        self.available
            .iter()
            .zip(&self.shown)
            .filter(|&(_, &s)| s)
            .map(|(d, _)| d.selection_label())
            .collect()
    }
}

/// A DICOM instance that was loaded as part of an RT bundle. Shown in the MPR
/// sidebar so the user can re-open it as an attribute view without going back
/// to the structure-view panel.
#[derive(Clone, Debug)]
pub struct LoadedInstanceRef {
    /// Short display label, e.g. "RTSTRUCT", "RTPLAN", "RTDOSE".
    pub label: String,
    pub modality: String,
    /// Where the instance lives.
    pub instance: crate::backend::InstanceRef,
}

impl LoadedInstanceRef {
    pub fn new(
        label: impl Into<String>,
        modality: impl Into<String>,
        instance: crate::backend::InstanceRef,
    ) -> Self {
        Self {
            label: label.into(),
            modality: modality.into(),
            instance,
        }
    }

    /// An instance whose label is its modality ("RTSTRUCT", "RTPLAN", …).
    pub fn of_modality(modality: &str, instance: crate::backend::InstanceRef) -> Self {
        Self::new(modality, modality, instance)
    }
}

/// Per-volume metadata staged during the streaming-build phase.
#[derive(Clone, Debug, Default)]
pub struct PendingVolumeMeta {
    pub spacing_mm: Option<(f32, f32, f32)>,
    pub iop: Option<[f32; 6]>,
    pub modality: Option<String>,
    /// MR sequence, region and fat suppression (plan-38); `None` for every
    /// other modality.
    pub mr: Option<crate::model::MrAcquisition>,
}

/// A point marker — either placed by the user via double-click or derived from
/// an RT plan isocenter. Coordinates are in DICOM patient LPS millimetres.
#[derive(Clone)]
pub struct PointMarker {
    pub x_mm: f32,
    pub y_mm: f32,
    pub z_mm: f32,
    pub hu: f32,
    /// Dose value sampled from the first visible overlay at click time, if present.
    pub dose_gy: Option<f32>,
    pub kind: MarkerKind,
}

// ── Geometry tools ───────────────────────────────────────────────────────────

/// Which measurement tool is currently active (and how far along its multi-click
/// placement flow). `None` is the default — double-click places a point marker.
#[derive(Clone, Default)]
pub enum GeometryTool {
    #[default]
    None,
    Distance(DistancePhase),
    Angle(AnglePhase),
}

#[derive(Clone)]
pub enum DistancePhase {
    WaitingFirst,
    /// First endpoint already placed; awaiting the second click.
    WaitingSecond([f32; 3]),
}

#[derive(Clone)]
// Variants intentionally share the `Waiting` prefix: they name successive
// input-collection states; `First`/`Second`/`Third` alone would read less clearly.
#[allow(clippy::enum_variant_names)]
pub enum AnglePhase {
    WaitingFirst,
    /// First arm point placed; awaiting the vertex click.
    WaitingSecond([f32; 3]),
    /// First arm point and vertex placed; awaiting the second arm click.
    WaitingThird([f32; 3], [f32; 3]),
}

/// A completed geometry measurement stored on the viewer.
/// Coordinates are `[x_mm, y_mm, z_mm]` in the same voxel-space convention
/// as `PointMarker` (i.e. voxel index × per-axis spacing).
#[derive(Clone)]
pub enum GeometryItem {
    Distance {
        p1: [f32; 3],
        p2: [f32; 3],
    },
    Angle {
        arm1: [f32; 3],
        apex: [f32; 3],
        arm2: [f32; 3],
    },
}
