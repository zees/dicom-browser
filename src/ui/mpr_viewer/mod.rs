use egui::{Color32, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2};

use std::sync::{Arc, mpsc};

use crate::config::{
    ContourCapture, ContourDisplay, DoseInterpolation, ImageInterpolation, IsoSurfaceSmoothing,
    OrientationMarker,
};
use crate::model::{
    Cursor3D, ImageVolume, OverlayLayer, RawFrame, RtPlan, Structure3D, VolumeGeometry,
};

mod bev;
mod body_region;
mod conformity;
mod deface;
mod dose_layer;
mod dvh;
mod field_layer;
mod geometry;
mod image_grid_layer;
mod image_sets;
mod info_pane;
pub(crate) mod linac_room;
mod object_downloads;
mod orientation_figure;
mod reference_check;
mod rt_images;
mod slice_extraction;
mod structure_cache;
mod structure_masks;
mod structure_mesh;
pub mod structure_preview;
mod three_d;
mod types;
mod viewer_bev;
mod viewer_dose;
mod viewer_structures;
mod viewer_volume;
mod viewport_render;
mod workspace_state;

/// One-time GPU resource setup for the 3D info pane. Call at app start with
/// `cc.wgpu_render_state`.
pub fn three_d_ensure_renderer(render_state: &eframe::egui_wgpu::RenderState) {
    three_d::ensure_renderer(render_state);
}

use info_pane::{ensure_active_info_pane, show_info_content, show_info_sidebar};
use slice_extraction::{
    BaseOverrideParams, RegMappingParams, RegOverlayParams, extract_slice_image,
};
use types::{
    BevState, HoveredVertex, InfoPaneKind, MaximizedQuadrant, Plane, RegEditGesture,
    StructureBuildMsg, StructureMaskCache, ViewportState,
};

/// A registration matrix (row-major 4×4) and its inverse.
type RegMatrixPair = ([[f32; 4]; 4], [[f32; 4]; 4]);

// ---------------------------------------------------------------------------
// Public types (defined in types.rs, re-exported here)
// ---------------------------------------------------------------------------

pub use image_grid_layer::ImageGrid;
pub use image_sets::{
    BaseImageSet, BaseSetState, BundleImageSets, BundleImageSetsStatus, LoadedBaseSet,
};
pub use orientation_figure::{draw_patient_badge, set_hand_colors as set_figure_hand_colors};
pub use types::{
    GeometryItem, GeometryTool, LoadedInstanceRef, PatientInfo, PendingVolumeMeta, PointMarker,
    RtBundleDisplayInfo, RtDoseSelection,
};
pub use viewport_render::labels::anatomical_edge_labels;

/// Default opacity of the 3D pane's isodose shells. Low enough that a nested
/// set stays legible with the hot spot visible through it.
pub const DEFAULT_ISODOSE_ALPHA: f32 = 0.35;
/// Opacity bounds for those shells. The floor is above zero so the toggle,
/// not the slider, is what turns them off.
pub const ISODOSE_ALPHA_RANGE: std::ops::RangeInclusive<f32> = 0.05..=1.0;

// ---------------------------------------------------------------------------
// MprViewer
// ---------------------------------------------------------------------------

/// Multi-planar reconstruction viewer.
///
/// Displays three linked viewports — axial (top-left), coronal (top-right),
/// and sagittal (bottom-left) — driven by a shared [`Cursor3D`].
///
/// # Interaction
/// - **Scroll wheel** (while hovering a viewport): advance or retreat the
///   out-of-plane slice for that viewport.  The other two viewports pan
///   automatically so the crosshair stays aligned.
/// - **Drag**: pan the in-plane image of the hovered viewport.  The other
///   two viewports update their out-of-plane slice index accordingly.
///
/// The crosshair is always drawn at the centre of each viewport; the image
/// world moves under it.
///
/// # Extension points
/// [`overlays`] and [`structures`] are intentionally public `Vec`s.  When
/// dose-wash overlays or RT contour structures become available they can be
/// pushed into these collections without changing the viewer's core
/// architecture.
pub struct MprViewer {
    // ── Raw frames, kept for W/L re-application and streaming build ─────────
    frames: Vec<RawFrame>,
    frame_order: Vec<(usize, usize)>,
    frame_sop_uids: Vec<String>,

    // ── Volume ──────────────────────────────────────────────────────────────
    pub volume: Option<Arc<ImageVolume>>,
    /// Fired when this tab's first volume lands (`on_mpr_volume_ready`), so a
    /// dose that loaded alongside can convert its pixels without competing with
    /// the image load. Dropping it — an error, the tab closing — releases the
    /// dose as well.
    pub first_image_signal: Option<std::sync::mpsc::Sender<()>>,

    // ── Shared display state ─────────────────────────────────────────────────
    /// 3-D cursor in voxel space — single source of truth for all viewports.
    pub cursor: Cursor3D,
    pub window_center: f64,
    pub window_width: f64,
    pub error: Option<String>,
    /// Non-fatal load notices (referenced images that were skipped, …). Shown as
    /// a dismissible banner above the viewports; the viewer stays fully usable.
    pub warnings: Vec<String>,

    // ── Per-viewport state: [0]=Axial, [1]=Coronal, [2]=Sagittal ────────────
    viewports: [ViewportState; 3],

    /// Staging area for spacing/iop/modality between worker messages and the
    /// background `ImageVolume::build` call. After the volume arrives via
    /// [`apply_volume`] the authoritative values live on the volume itself
    /// — use [`MprViewer::iop`] / [`MprViewer::spacing`] helpers to read them.
    pub pending: PendingVolumeMeta,

    /// Progress of the background volume build: `(slices_done, total_slices)`.
    pub build_progress: Option<(usize, usize)>,

    // ── Patient demographics (displayed in the info pane) ────────────────────
    pub patient: PatientInfo,
    active_info_pane: InfoPaneKind,
    /// Active pane in the sidebar Info Panes section. `None` means the
    /// section is collapsed. Only one meta pane can be open at a time.
    active_meta_pane: Option<InfoPaneKind>,
    rt_plan: Option<RtPlan>,
    /// The bundle's plan-referenced RT Images and their lazy loads, drawn by
    /// the MLC pane in ROI mode (plan-53).
    rt_images: rt_images::RtImageState,
    /// PatientPosition (0018,5100) of the loaded image series. The *fallback*
    /// source for the RT beam frame: a plan states its own patient setup, and
    /// that wins where it exists — see [`MprViewer::patient_position`].
    ///
    /// Deliberately not stored in `pending`, which `prepare_for_build` drains
    /// into the finished `ImageVolume`; this outlives the build without being
    /// threaded through it.
    pub image_patient_position: Option<crate::model::PatientPosition>,
    bev_state: BevState,
    three_d_state: three_d::ThreeDState,

    /// Set to `true` once `prepare_for_build()` drains the frames and a
    /// background thread has started building the volume.  Cleared by
    /// `apply_volume()`.  Distinguishes "building" from "no data yet".
    building: bool,

    /// Whether any Gray frame was ever added — survives the frame drain so
    /// the W/L controls keep rendering after `prepare_for_build()`.
    has_gray_frames: bool,

    /// Cached texture of a single raw axial frame, shown while the volume is
    /// still being built (avoids a blank screen during the build phase).
    placeholder_tex: Option<TextureHandle>,

    /// Zoom multiplier applied on top of the fit-to-viewport scale.
    /// 1.0 = fit exactly, >1 = zoomed in, <1 = zoomed out.
    /// Controlled by Ctrl + scroll wheel, applied to all viewports.
    zoom: f32,

    // ── Future extension points ──────────────────────────────────────────────
    /// Dose-wash / PET / secondary-volume overlays.
    pub overlays: Vec<OverlayLayer>,
    /// RT structure contours (not yet rendered).
    ///
    /// INVARIANT: `structures[i]` is identity — every side-array below
    /// (`structure_visibility_touched`, `structure_deferred_large`,
    /// `structure_volume_mm3`, `structure_auto_activate_pending`,
    /// `structure_dvh_selected`, plus the DVH and conformity caches and the
    /// structure mask cache) is keyed by the same index `i` and must be resized/reordered
    /// in lockstep with `structures`. The lockstep-construction logic lives
    /// in `viewer_structures.rs::set_structures`; `structure_masks.rs::
    /// ensure_structure_masks` is a second site that resizes these same
    /// vecs (after auto-deferral) and must be kept in sync with it. Never
    /// reorder, renumber, or filter `structures` without updating both.
    pub structures: Vec<Structure3D>,
    structure_masks: Option<StructureMaskCache>,
    structure_masks_dirty: bool,
    structure_masks_pending: Option<mpsc::Receiver<StructureBuildMsg>>,
    structure_build_progress: Option<(usize, usize)>,
    structure_build_generation: u64,
    structure_visibility_touched: Vec<bool>,
    structure_deferred_large: Vec<bool>,
    structure_volume_mm3: Vec<Option<f32>>,
    structure_auto_activate_pending: Vec<bool>,
    /// Per-structure "include in DVH" flag, independent of MPR visibility so
    /// the DVH pane can show a curated subset (e.g. targets + OARs) without
    /// also forcing them all to be drawn over the slice images.
    pub structure_dvh_selected: Vec<bool>,
    /// `false` until the first `ensure_structure_masks` pass populates
    /// `structure_dvh_selected` by mirroring the post-deferral visibility.
    /// Subsequent passes leave the user's choices alone.
    structure_dvh_selection_initialized: bool,
    /// Cumulative DVH per structure (filled lazily when the DVH pane is shown).
    dvh_cache: Vec<Option<dvh::Dvh>>,
    /// Conformity metrics per structure, filled lazily for the DVH-selected
    /// prescription targets. Outer `None`: not computed yet; inner `None`:
    /// computed, but the target misses the dose grid. Keyed and cleared like
    /// `dvh_cache`.
    conformity_cache: Vec<Option<Option<conformity::Conformity>>>,
    /// Set when the DVH cache should be discarded (structures or dose changed).
    dvh_dirty: bool,
    /// When `true`, the DVH tooltip sorts entries alphabetically by name.
    /// When `false` (default), sorts by volume fraction at cursor (largest first).
    dvh_sort_alphabetical: bool,
    /// When `true`, the DVH plot labels its dose axis in absolute Gy.
    /// When `false` (default), as a percentage of the maximum dose.
    dvh_dose_axis_gy: bool,

    /// Point markers placed by double-clicking in any viewport.
    pub markers: Vec<PointMarker>,
    /// Completed geometry measurements (distance, angle) placed via the Geometry tools.
    pub geometry_items: Vec<GeometryItem>,
    /// Currently active geometry tool and its in-progress placement state.
    pub active_geometry_tool: GeometryTool,
    /// Endpoint being dragged: `(geometry_items index, endpoint index)`.
    /// Distance: 0=p1, 1=p2.  Angle: 0=arm1, 1=apex, 2=arm2.
    pub(super) geometry_drag: Option<(usize, usize)>,

    /// RT bundle instances that were loaded to build this viewer
    /// (e.g. RTSTRUCT, RTPLAN, RTDOSE). Displayed in the sidebar so the user
    /// can open their attributes without going back to the structure-view panel.
    pub loaded_instances: Vec<LoadedInstanceRef>,
    /// Set when a "View" button in the sidebar is clicked — drained by the tab system.
    pub pending_open_instance: Option<LoadedInstanceRef>,
    /// A representative instance from the native (acquired) plane of the series.
    /// Used by the eye button in the Axial viewport to open the series in an
    /// Attribute Viewer.
    pub native_instance_ref: Option<LoadedInstanceRef>,
    /// SOPInstanceUIDs in Z-slice order (same ordering as the built volume).
    /// Index `n` holds the SOP UID of axial slice `n`.
    pub slice_sop_uids: Vec<String>,
    /// BRTO reference check of the loaded contours against `slice_sop_uids`
    /// (plan-76 §3.4), recomputed by `ensure_reference_check` when the volume,
    /// the structures or the UIDs change.
    reference_check: Option<reference_check::ReferenceCheck>,
    /// The ROI pane's explicit BRTO conformance check: also flag contours that
    /// reference no image. Off by default — HDSS and older exports carry none.
    pub(crate) brto_flag_unreferenced: bool,

    /// Summary info derived from the RT bundle (label + date/time). Shown as
    /// "Plan" and "Date" rows below the patient demographics in the sidebar.
    pub rt_bundle_info: Option<RtBundleDisplayInfo>,

    /// Dose selection state when the RT bundle contains more than one RTDOSE
    /// instance. `None` for non-RT tabs and single-dose bundles.
    pub rt_dose_selection: Option<RtDoseSelection>,
    /// Decoded dose grids by SOP UID so re-selecting doses never re-downloads.
    pub dose_grid_cache: std::collections::HashMap<String, crate::model::DecodedDose>,
    /// How doses from other frames of reference are placed on this tab's
    /// canvas (a dose-baseline bundle, plan-73); `None` everywhere else.
    pub dose_placement: Option<std::sync::Arc<crate::model::DosePlacement>>,

    /// Series Description of the loaded image series. Shown as a "Series" row
    /// in the sidebar when no RT bundle info is present.
    pub series_description: Option<String>,
    /// Raw DICOM DA (0008,0021) for the series, empty when not available.
    pub series_date: String,
    /// Raw DICOM TM (0008,0031) for the series, empty when not available.
    pub series_time: String,

    // ── Registration overlay (optional) ──────────────────────────────────────
    /// Secondary series volume to overlay (resampled into primary space).
    pub reg_secondary: Option<Arc<ImageVolume>>,
    /// ImageOrientationPatient of the secondary series.
    pub reg_secondary_iop: Option<[f32; 6]>,
    /// Secondary→primary 4×4 matrix (forward direction).
    pub reg_matrix_fwd: Option<[[f32; 4]; 4]>,
    /// Primary→secondary 4×4 matrix (inverse; used for per-pixel lookup).
    pub reg_matrix_inv: Option<[[f32; 4]; 4]>,
    /// 0 = primary only (blue), 1 = secondary only (amber).
    pub reg_blend: f32,
    pub reg_show_primary: bool,
    pub reg_show_secondary: bool,
    pub reg_secondary_wc: f64,
    pub reg_secondary_ww: f64,
    /// Right-drag windowing adjusts the secondary (amber) window instead of the
    /// primary one. Only honoured while a secondary volume is loaded.
    pub reg_drag_secondary: bool,
    /// The secondary→primary matrix and its inverse as loaded from the REG
    /// object. `reg_matrix_fwd`/`reg_matrix_inv` are these with
    /// `reg_adjustment` applied; the loaded pair itself is never modified.
    reg_matrix_loaded: Option<RegMatrixPair>,
    /// Deformable registration (plan-51): the Registered → Source mapping and
    /// what the Overlay pane shows about it. Exclusive with the rigid
    /// matrices above, which stay `None` while this is set.
    pub reg_deformable: Option<(
        Arc<crate::model::DeformableMapping>,
        Arc<crate::model::DeformableInfo>,
    )>,
    /// Overlay pane toggle: show the Source with the deformation switched off,
    /// i.e. through the rigid pre-/post-deformation matrices alone.
    reg_show_undeformed: bool,
    /// Overlay pane: the deformation-field arrows and grid.
    reg_field: field_layer::FieldOverlay,
    /// Another image grid to outline over the slices: a phantom preview's
    /// export grid, kept in step with the form by the app.
    image_grid: Option<image_grid_layer::ImageGrid>,
    /// Sidebar toggle for `image_grid`.
    image_grid_visible: bool,
    /// The user's rigid adjustment of the secondary image set (edit mode).
    reg_adjustment: crate::model::RigidAdjustment,
    /// Edit mode (Overlay pane): left-drag in the viewports moves the
    /// secondary image set while the primary stays fixed.
    reg_edit_mode: bool,
    /// Display the registration as loaded while keeping `reg_adjustment`, to
    /// compare the original against the edited one.
    reg_show_original: bool,
    /// Gesture of the edit-mode left-drag in progress, fixed at press time.
    reg_edit_drag: Option<RegEditGesture>,
    /// Workspace-restored secondary window, held until the secondary volume
    /// arrives so its DICOM default does not overwrite it.
    pending_reg_secondary_wl: Option<(f64, f64)>,
    /// Workspace-restored registration edit (`reg_adjustment`,
    /// `reg_show_original`), held until the REG arrives so `apply_reg_overlay`
    /// does not reset it.
    pending_reg_adjustment: Option<(crate::model::RigidAdjustment, bool)>,

    // ── Alternate background image sets (registration base swap) ──────────────
    /// Other referenced image sets that can be swapped into the background. The
    /// native (canvas) volume is `selected_base == 0`; alternates are indexed
    /// `1..=alt_bases.len()`.
    pub alt_bases: Vec<BaseImageSet>,
    /// 0 = native `self.volume`; `k` = `alt_bases[k-1]`.
    pub selected_base: usize,
    /// An on-demand set the app should start loading (drained after `show`).
    pending_base_load: Option<image_sets::BaseSetLoadRequest>,
    /// Series UID of the set to show as soon as it has loaded.
    base_select_pending: Option<String>,
    /// Workspace-restored selection, held until the candidate list holds it.
    pending_base_selection: Option<String>,
    /// Set on RT bundle tabs: the Patient Overview that lists their
    /// registered image sets (plan-52). `None` on every other tab.
    pub bundle_image_sets: Option<image_sets::BundleImageSets>,
    /// Native window/level of the MPR views and of the MLC view's image,
    /// saved when switching to an alternate so they can be restored on return.
    native_wl: Option<((f64, f64), (f64, f64))>,

    /// Texture filter for displayed slice imagery. Controlled via File→Settings.
    pub image_interpolation: ImageInterpolation,

    /// Dose-grid sampling for the dose wash and the point-dose readouts.
    /// Controlled via File→Settings→Dose.
    pub dose_interpolation: DoseInterpolation,

    /// Whether the corner patient-orientation figure is drawn in the viewports
    /// and the 3D pane. Controlled via File→Settings; the anatomical edge
    /// letters are drawn regardless.
    pub orientation_marker: OrientationMarker,

    /// Whether a small readout box follows the cursor in the MPR viewports,
    /// showing the patient (LPS) coordinate, the image value, and the dose
    /// there when a dose overlay is shown. Seeded from File→Settings and
    /// toggled per viewer by a right-button double-click inside a viewport.
    pub show_value_tooltip: bool,

    /// Window/level readout shown while right-drag windowing: the viewport
    /// index the drag started in and the `egui` time the drag was last
    /// active. Kept for a few seconds after the drag ends, then cleared.
    window_readout: Option<(usize, f64)>,

    /// How RT structure contours are drawn. Controlled via File→Settings.
    /// DVH always uses the smoothed mesh regardless of this setting.
    pub contour_display: ContourDisplay,

    /// Show small dots at contour vertices (axial) and computed crossings
    /// (coronal / sagittal) while in raw contour-display mode. Hovering a
    /// dot shows its patient-mm coordinates.
    pub show_contour_vertices: bool,

    /// Raw-mode axial capture range and its custom half-width (mm). Controls
    /// how far a recorded contour plane may sit from the current slice and
    /// still be drawn. Controlled via File→Settings; display-only.
    pub contour_capture: ContourCapture,
    pub contour_capture_mm: f32,

    /// How heavily the 3D-pane iso-surfaces are smoothed: a pre-blur of the
    /// image volume on the CT/Otsu paths, of the body's distance field on the
    /// MR path. Controlled via File→Settings; a change forces a fresh
    /// iso-surface build.
    pub iso_smoothing: IsoSurfaceSmoothing,

    /// Whether the bone iso-surface is drawn in the 3D pane — the calibrated
    /// one on CT, or the MR estimate where [`Self::mr_bone_surface`] built one.
    /// Controlled via File→Settings; the toggle takes effect immediately
    /// (no rebuild required — the bone mesh stays cached on the GPU and is
    /// simply skipped during the paint callback while this is `false`).
    pub show_bone_surface: bool,

    /// Whether the 3D pane attempts the experimental bone estimate on MR
    /// volumes. Controlled via File→Settings. Unlike `show_bone_surface` this
    /// is not a display flag: the mesh does not exist until it is on, so a
    /// change forces a fresh iso-surface build.
    pub mr_bone_surface: bool,

    /// Whether the skin (outer body) iso-surface is drawn in the 3D pane.
    /// Like `show_bone_surface`, the toggle takes effect immediately — the
    /// skin mesh stays cached on the GPU and is simply skipped during the
    /// paint callback while this is `false`. Defaults to `true`.
    pub show_skin_surface: bool,

    /// Whether treatment beam overlays are drawn in the 3D pane.
    pub show_treatment_beams: bool,
    /// Whether setup beam overlays are drawn in the 3D pane.
    pub show_setup_beams: bool,

    /// Whether translucent isodose shells are drawn in the 3D pane. One shell
    /// per dose-wash colour stop, so the 3D levels and the 2D wash always
    /// agree. The meshes are built only while this is on — see
    /// `three_d::spawn_isodose_build`.
    pub show_isodose_surfaces: bool,
    /// Opacity of those shells in `[0.05, 1.0]`, edited from the checkbox's
    /// hover tooltip. Applied per frame through the 3D camera uniform, so
    /// dragging it never rebuilds or re-uploads a mesh.
    pub isodose_alpha: f32,

    /// Index into `structures` of the contour currently under the cursor in
    /// any of the three MPR viewports. Drives cross-viewport highlight, the
    /// ROI tooltip, and the matching DVH curve highlight. Updated each frame
    /// from the hit-test inside `draw_structure_overlays`.
    pub(super) hovered_structure: Option<usize>,

    /// The raw-mode contour vertex under the cursor: `(structure index,
    /// patient-local mm)`. Set from the viewport holding the mouse and fed back
    /// into every viewport so the same recorded point is also ringed in the
    /// other ACS views where it falls within the shown slice. Updated each frame
    /// alongside `hovered_structure`.
    pub(super) hovered_vertex: Option<HoveredVertex>,

    /// Which quadrant — axial / coronal / sagittal viewport or info pane — is
    /// currently maximized to cover the whole 2×2 grid. `None` (the default)
    /// means the standard 2×2 layout is showing.
    maximized_quadrant: Option<MaximizedQuadrant>,

    /// When `true` the app should render this viewer full-screen, hiding all
    /// other panels and the OS title bar. Toggled by the button in the
    /// lower-right corner of the viewer.
    pub app_fullscreen: bool,

    /// RT objects (dose, structure set) still downloading for this tab, keyed
    /// by SOP Instance UID. Shown as their own progress lines, which outlive
    /// the image series' progress: over a slow link a dose lands minutes after
    /// the last image, and the tab must not look finished meanwhile.
    pub object_downloads: std::collections::BTreeMap<String, crate::model::ObjectDownload>,

    /// The defacing tool (plan-57): cut plane, dental block, preview and the
    /// hand-off to an anonymize tab.
    pub(crate) deface: deface::DefaceTool,
}

impl MprViewer {
    /// Construct an empty MPR tab for the given patient.
    ///
    /// Window/Level defaults to `(0.0, 1.0)`; each worker overwrites this with
    /// an auto-window computed from the first decoded frame (via the
    /// `SeriesViewerWl` task result) before anything is painted, so the
    /// initial value is never seen in practice.
    pub fn new(patient: PatientInfo) -> Self {
        Self {
            frames: Vec::new(),
            frame_order: Vec::new(),
            frame_sop_uids: Vec::new(),
            volume: None,
            first_image_signal: None,
            cursor: Cursor3D::new(0.0, 0.0, 0.0),
            window_center: 0.0,
            window_width: 1.0,
            error: None,
            warnings: Vec::new(),
            viewports: [
                ViewportState::new(Plane::Axial),
                ViewportState::new(Plane::Coronal),
                ViewportState::new(Plane::Sagittal),
            ],
            pending: PendingVolumeMeta::default(),
            build_progress: None,
            building: false,
            has_gray_frames: false,
            placeholder_tex: None,
            zoom: 1.0,
            overlays: Vec::new(),
            structures: Vec::new(),
            structure_masks: None,
            structure_masks_dirty: true,
            structure_masks_pending: None,
            structure_build_progress: None,
            structure_build_generation: 0,
            structure_visibility_touched: Vec::new(),
            structure_deferred_large: Vec::new(),
            structure_volume_mm3: Vec::new(),
            structure_auto_activate_pending: Vec::new(),
            structure_dvh_selected: Vec::new(),
            structure_dvh_selection_initialized: false,
            dvh_cache: Vec::new(),
            conformity_cache: Vec::new(),
            dvh_dirty: true,
            dvh_sort_alphabetical: false,
            dvh_dose_axis_gy: false,
            markers: Vec::new(),
            geometry_items: Vec::new(),
            active_geometry_tool: GeometryTool::None,
            geometry_drag: None,
            loaded_instances: Vec::new(),
            pending_open_instance: None,
            native_instance_ref: None,
            slice_sop_uids: Vec::new(),
            reference_check: None,
            brto_flag_unreferenced: false,
            rt_bundle_info: None,
            rt_dose_selection: None,
            dose_grid_cache: std::collections::HashMap::new(),
            dose_placement: None,
            series_description: None,
            series_date: String::new(),
            series_time: String::new(),
            patient,
            active_info_pane: InfoPaneKind::MlcView,
            active_meta_pane: None,
            rt_plan: None,
            rt_images: rt_images::RtImageState::default(),
            image_patient_position: None,
            bev_state: BevState::new(),
            three_d_state: three_d::ThreeDState::new(),
            reg_secondary: None,
            reg_secondary_iop: None,
            reg_matrix_fwd: None,
            reg_matrix_inv: None,
            reg_blend: 0.5,
            reg_show_primary: true,
            reg_show_secondary: true,
            reg_secondary_wc: 128.0,
            reg_secondary_ww: 256.0,
            reg_drag_secondary: false,
            reg_matrix_loaded: None,
            reg_deformable: None,
            reg_show_undeformed: false,
            reg_field: field_layer::FieldOverlay::default(),
            image_grid: None,
            image_grid_visible: true,
            reg_adjustment: crate::model::RigidAdjustment::IDENTITY,
            reg_edit_mode: false,
            reg_show_original: false,
            reg_edit_drag: None,
            pending_reg_secondary_wl: None,
            pending_reg_adjustment: None,
            alt_bases: Vec::new(),
            selected_base: 0,
            pending_base_load: None,
            base_select_pending: None,
            pending_base_selection: None,
            bundle_image_sets: None,
            native_wl: None,
            image_interpolation: crate::config::AppSettings::load_or_default().image_interpolation,
            dose_interpolation: crate::config::AppSettings::load_or_default().dose_interpolation,
            orientation_marker: crate::config::AppSettings::load_or_default().orientation_marker,
            show_value_tooltip: crate::config::AppSettings::load_or_default().show_value_tooltip,
            window_readout: None,
            contour_display: crate::config::AppSettings::load_or_default().contour_display,
            show_contour_vertices: crate::config::AppSettings::load_or_default()
                .show_contour_vertices,
            contour_capture: crate::config::AppSettings::load_or_default().contour_capture,
            contour_capture_mm: crate::config::AppSettings::load_or_default().contour_capture_mm,
            iso_smoothing: crate::config::AppSettings::load_or_default().iso_smoothing,
            show_bone_surface: crate::config::AppSettings::load_or_default().show_bone_surface,
            mr_bone_surface: crate::config::AppSettings::load_or_default().mr_bone_surface,
            show_skin_surface: true,
            show_treatment_beams: true,
            show_setup_beams: false,
            show_isodose_surfaces: false,
            isodose_alpha: DEFAULT_ISODOSE_ALPHA,
            hovered_structure: None,
            hovered_vertex: None,
            maximized_quadrant: None,
            app_fullscreen: false,
            object_downloads: std::collections::BTreeMap::new(),
            deface: deface::DefaceTool::new(),
        }
    }

    /// What the defacing tool asks the app for this frame (plan-57 §6).
    pub(crate) fn take_deface_outgoing(&mut self) -> Option<deface::DefaceOutgoing> {
        self.deface.take_outgoing()
    }

    /// A *Confirm: no face* given this frame (Strict).
    pub(crate) fn take_deface_no_face(&mut self) -> Option<deface::NoFaceConfirmation> {
        self.deface.take_no_face()
    }

    fn slice_texture_options(&self) -> TextureOptions {
        match self.image_interpolation {
            ImageInterpolation::Linear => TextureOptions::LINEAR,
            ImageInterpolation::Nearest => TextureOptions::NEAREST,
        }
    }

    /// Banner for non-fatal load notices: one collapsed line per warning (its
    /// first line), expandable to the full detail, and a ✕ that clears them all.
    /// Drawn before the viewport layout so it shrinks the grid instead of
    /// overlapping it.
    fn show_warning_banner(&mut self, ui: &mut egui::Ui) {
        if self.warnings.is_empty() {
            return;
        }
        let mut dismissed = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.colored_label(Color32::from_rgb(255, 190, 60), "⚠");
                ui.vertical(|ui| {
                    for (i, warning) in self.warnings.iter().enumerate() {
                        let mut lines = warning.lines();
                        let head = lines.next().unwrap_or_default();
                        egui::CollapsingHeader::new(
                            RichText::new(head).color(Color32::from_rgb(255, 190, 60)),
                        )
                        .id_salt(("mpr_warning", i))
                        .show(ui, |ui| {
                            for line in lines {
                                ui.label(line);
                            }
                        });
                    }
                });
                if ui
                    .button("✕")
                    .on_hover_text("Dismiss these notices")
                    .clicked()
                {
                    dismissed = true;
                }
            });
        });
        if dismissed {
            self.warnings.clear();
        }
    }

    // -----------------------------------------------------------------------
    // Main show method
    // -----------------------------------------------------------------------

    pub fn show(&mut self, ui: &mut egui::Ui) {
        // ── Error ────────────────────────────────────────────────────────────
        if let Some(err) = self.error.clone() {
            ui.add_space(8.0);
            ui.colored_label(Color32::RED, format!("Error: {err}"));
            return;
        }

        // Dose selection dialog — rendered before the volume check so an
        // ambiguous dose-only bundle (nothing loaded yet) can still offer it.
        self.show_dose_selection_dialog(ui.ctx());

        // ── Loading placeholders ──────────────────────────────────────────────
        if self.volume.is_none() {
            if self.building || !self.frames.is_empty() {
                self.show_building(ui);
            } else {
                let awaiting_dose_choice = self
                    .rt_dose_selection
                    .as_ref()
                    .is_some_and(|s| !s.loading && !s.shown.iter().any(|&b| b));
                let hint = if awaiting_dose_choice {
                    "Select the dose(s) to display."
                } else {
                    "No frames loaded yet…"
                };
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new(hint).italics().color(Color32::GRAY));
                });
            }
            return;
        }

        self.poll_structure_cache_build(ui.ctx());
        self.sync_deface(ui.ctx());
        self.show_warning_banner(ui);

        // ── Layout ────────────────────────────────────────────────────────────
        //
        //   ┌──────────────┬──────────────┬──────────┐
        //   │   Axial      │   Coronal    │ Patient  │
        //   │   [0]        │   [1]        │ + tabs   │
        //   ├──────────────┼──────────────┤          │
        //   │   Sagittal   │  Info panel  │          │
        //   │   [2]        │              │          │
        //   └──────────────┴──────────────┴──────────┘
        //
        let avail = ui.available_rect_before_wrap();
        let half_h = (avail.height() / 2.0).max(1.0);
        let side_w = (avail.width() * 0.18).clamp(160.0, 240.0);
        let col_w = ((avail.width() - side_w) / 2.0).max(1.0);

        // 2×2 layout coordinates; the rect of whichever quadrant is maximized
        // gets replaced with `full_quad_area` below, and the other three are
        // skipped at render time.
        let full_quad_area = Rect::from_min_size(avail.min, Vec2::new(col_w * 2.0, avail.height()));
        let mut vp_rects = [
            Rect::from_min_size(avail.min, Vec2::new(col_w, half_h)),
            Rect::from_min_size(avail.min + Vec2::new(col_w, 0.0), Vec2::new(col_w, half_h)),
            Rect::from_min_size(avail.min + Vec2::new(0.0, half_h), Vec2::new(col_w, half_h)),
        ];
        let mut info_content_rect = Rect::from_min_size(
            avail.min + Vec2::new(col_w, half_h),
            Vec2::new(col_w, half_h),
        );
        let mut vp_visible = [true; 3];
        let mut info_visible = true;
        match self.maximized_quadrant {
            Some(MaximizedQuadrant::Axial) => {
                vp_rects[0] = full_quad_area;
                vp_visible[1] = false;
                vp_visible[2] = false;
                info_visible = false;
            }
            Some(MaximizedQuadrant::Coronal) => {
                vp_rects[1] = full_quad_area;
                vp_visible[0] = false;
                vp_visible[2] = false;
                info_visible = false;
            }
            Some(MaximizedQuadrant::Sagittal) => {
                vp_rects[2] = full_quad_area;
                vp_visible[0] = false;
                vp_visible[1] = false;
                info_visible = false;
            }
            Some(MaximizedQuadrant::InfoPane) => {
                info_content_rect = full_quad_area;
                vp_visible = [false; 3];
            }
            None => {}
        }
        let info_side_rect = Rect::from_min_size(
            avail.min + Vec2::new(col_w * 2.0, 0.0),
            Vec2::new(side_w, avail.height()),
        );

        ui.allocate_rect(avail, Sense::hover());

        ensure_active_info_pane(self);

        // ── Async texture refresh ─────────────────────────────────────────────
        {
            const NAMES: [&str; 3] = ["mpr_axial", "mpr_coronal", "mpr_sagittal"];
            let ctx = ui.ctx().clone();
            let cursor = self.cursor;
            let wc = self.window_center;
            let ww = self.window_width;

            let vol_arc = self.volume.as_ref().map(Arc::clone);

            let primary_iop: [f32; 6] = self.iop_or_identity();
            let overlay_snapshot: Option<RegOverlayParams> = {
                let mapping = match (&self.reg_deformable, self.reg_matrix_inv) {
                    (Some((d, _)), _) if self.reg_show_undeformed => {
                        Some(RegMappingParams::Rigid(d.undeformed_matrix()))
                    }
                    (Some((d, _)), _) => Some(RegMappingParams::Deformable(Arc::clone(d))),
                    (None, Some(m)) => Some(RegMappingParams::Rigid(m)),
                    (None, None) => None,
                };
                match (&self.reg_secondary, self.reg_secondary_iop, mapping) {
                    (Some(sec), Some(sec_iop), Some(mapping)) => Some(RegOverlayParams {
                        secondary_vol: Arc::clone(sec),
                        secondary_iop: sec_iop,
                        mapping,
                        secondary_wc: self.reg_secondary_wc,
                        secondary_ww: self.reg_secondary_ww,
                        blend: self.reg_blend,
                        show_primary: self.reg_show_primary,
                        show_secondary: self.reg_show_secondary,
                    }),
                    _ => None,
                }
            };
            let overlay_arc: Arc<Option<RegOverlayParams>> = Arc::new(overlay_snapshot);

            // Base-image override: when an alternate set is selected, its pixels
            // fill the background (resampled onto the reference grid).
            let base_snapshot: Option<BaseOverrideParams> = self.base_override_params();
            let base_arc: Arc<Option<BaseOverrideParams>> = Arc::new(base_snapshot);

            let mut any_pending = false;
            let slice_tex_opts = self.slice_texture_options();
            let interpolate = matches!(self.image_interpolation, ImageInterpolation::Linear);
            for (i, vp) in self.viewports.iter_mut().enumerate() {
                // 1. Poll: has a background task finished?
                if let Some(rx) = &vp.pending
                    && let Ok(img) = rx.try_recv()
                {
                    vp.tex = Some(ctx.load_texture(NAMES[i], img, slice_tex_opts));
                    vp.pending = None;
                }

                // 2. Schedule: if dirty and no task is running, launch one.
                if vp.dirty
                    && vp.pending.is_none()
                    && let Some(vol) = vol_arc.as_ref().map(Arc::clone)
                {
                    let (tx, rx) = mpsc::channel();
                    vp.pending = Some(rx);
                    vp.dirty = false;
                    let plane = vp.plane;
                    let ctx2 = ctx.clone();
                    let ov_arc = Arc::clone(&overlay_arc);
                    let base_arc = Arc::clone(&base_arc);
                    rayon::spawn(move || {
                        let img = extract_slice_image(
                            &vol,
                            primary_iop,
                            cursor,
                            plane,
                            wc,
                            ww,
                            interpolate,
                            ov_arc.as_ref().as_ref(),
                            base_arc.as_ref().as_ref(),
                        );
                        let _ = tx.send(img);
                        ctx2.request_repaint();
                    });
                }

                if vp.pending.is_some() {
                    any_pending = true;
                }
            }

            if any_pending {
                ctx.request_repaint();
            }
        }

        // ── Snapshot of volume dimensions + spacing ───────────────────────────
        let vol_dims: Option<(usize, usize, usize)> = self
            .volume
            .as_ref()
            .map(|v| (v.n_slices(), v.rows(), v.cols()));

        // Every voxel <-> mm conversion below goes through the volume's
        // geometry: its slice axis may be non-uniform (plan-76).
        let geom: VolumeGeometry = self
            .volume
            .as_ref()
            .map(|v| v.geometry.clone())
            .unwrap_or_else(|| VolumeGeometry::uniform((1.0, 1.0, 1.0), 1));

        if let Some((nz, ny, nx)) = vol_dims {
            self.ensure_structure_masks((nz, ny, nx), geom.resolution_hint_mm(), ui.ctx());
        }
        self.ensure_reference_check();

        // ── Ctrl + scroll → zoom all viewports ───────────────────────────────
        ui.ctx().options_mut(|o| o.zoom_with_keyboard = false);

        let ctrl_scroll: f32 = ui.input(|i| {
            let hover_pos = i.pointer.hover_pos().unwrap_or_default();
            if !avail.contains(hover_pos) {
                return 0.0;
            }
            // Custom-GPU info panes (MLC / 3D) handle their own
            // Ctrl+scroll zoom; don't also drive the MPR zoom when the cursor
            // is over them. The check covers both normal and maximized layout
            // because `info_content_rect` already expands when maximized.
            if info_visible
                && (self.active_info_pane == InfoPaneKind::MlcView
                    || self.active_info_pane == InfoPaneKind::ThreeD)
                && info_content_rect.contains(hover_pos)
            {
                return 0.0;
            }
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::MouseWheel {
                        delta, modifiers, ..
                    } if modifiers.ctrl => Some(delta.y),
                    _ => None,
                })
                .sum()
        });
        if ctrl_scroll != 0.0 {
            self.zoom = crate::ui::zoom::zoom_by_scroll(self.zoom, ctrl_scroll);
        }

        // ── Per-viewport render + input ───────────────────────────────────────
        let (mut dirty, next_hover, next_hovered_vertex, cursor_in_any_viewport) =
            viewport_render::render_viewport_cells(self, ui, vol_dims, &geom, vp_rects, vp_visible);
        self.hovered_structure = if cursor_in_any_viewport {
            next_hover
        } else {
            None
        };
        self.hovered_vertex = if cursor_in_any_viewport {
            next_hovered_vertex
        } else {
            None
        };
        // ── Info content pane (bottom-middle, or full area if maximized) ────
        if info_visible {
            let painter = ui.painter().with_clip_rect(info_content_rect);
            painter.rect_filled(info_content_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(
                info_content_rect,
                0.0,
                Stroke::new(1.0, Color32::from_gray(55)),
                egui::StrokeKind::Outside,
            );

            let mut child =
                ui.new_child(egui::UiBuilder::new().max_rect(info_content_rect.shrink(8.0)));
            // `max_rect` is only a layout hint: a child ui inherits the parent's
            // clip rect, so any widget that asks for more room than the quadrant
            // has is still painted (and hit-tested) outside it. Clip explicitly.
            child.shrink_clip_rect(info_content_rect);
            show_info_content(self, &mut child, vol_dims, &geom, &mut dirty);
        }

        // ── Right-side patient/tabs pane ────────────────────────────────────
        {
            let painter = ui.painter().with_clip_rect(info_side_rect);
            painter.rect_filled(info_side_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(
                info_side_rect,
                0.0,
                Stroke::new(1.0, Color32::from_gray(55)),
                egui::StrokeKind::Outside,
            );

            let mut child =
                ui.new_child(egui::UiBuilder::new().max_rect(info_side_rect.shrink(8.0)));
            child.shrink_clip_rect(info_side_rect);
            show_info_sidebar(self, &mut child, vol_dims, &geom, &mut dirty);
        }

        // ── Propagate dirty flags ─────────────────────────────────────────────
        if dirty.axial {
            self.viewports[0].invalidate();
        }
        if dirty.coronal {
            self.viewports[1].invalidate();
        }
        if dirty.sagittal {
            self.viewports[2].invalidate();
        }

        // ── App-level fullscreen toggle (upper-right of the whole viewer) ─────
        // Added last so it sits on top of everything else in the hit-test order.
        {
            const BTN_SIZE: f32 = 22.0;
            const BTN_PAD: f32 = 6.0;
            let btn_rect = egui::Rect::from_min_size(
                egui::Pos2::new(avail.max.x - BTN_SIZE - BTN_PAD, avail.min.y + BTN_PAD),
                egui::Vec2::splat(BTN_SIZE),
            );
            let (label, tooltip) = if self.app_fullscreen {
                ("⊟", "Exit full screen")
            } else {
                ("⛶", "Expand viewer to full screen")
            };
            let button = egui::Button::new(
                RichText::new(label)
                    .size(14.0)
                    .color(Color32::from_rgb(240, 240, 240)),
            )
            .fill(Color32::from_rgb(36, 36, 36))
            .stroke(Stroke::new(1.0, Color32::from_gray(96)));
            if ui.put(btn_rect, button).on_hover_text(tooltip).clicked() {
                self.app_fullscreen = !self.app_fullscreen;
            }
        }
    }
}

// ---------------------------------------------------------------------------

/// Format a raw DICOM date string `YYYYMMDD` as `DD.MM.YYYY`.
/// Returns the original string unchanged if it doesn't match the expected length.
pub(crate) fn format_dicom_date(raw: &str) -> String {
    let s = raw.trim();
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) {
        format!("{}.{}.{}", &s[6..8], &s[4..6], &s[0..4])
    } else {
        s.to_owned()
    }
}
