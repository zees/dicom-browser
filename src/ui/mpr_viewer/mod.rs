use egui::{Color32, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2};
use log::debug;

use std::sync::{Arc, mpsc};

use crate::config::{ContourDisplay, ImageInterpolation, IsoSurfaceSmoothing};
use crate::model::{
    Cursor3D, ImageVolume, OverlayLayer, RawFrame, RtPlan, Structure3D, StructureGeometry,
};

mod bev;
mod dvh;
mod geometry;
mod info_pane;
mod slice_extraction;
mod structure_cache;
mod structure_masks;
mod structure_mesh;
mod three_d;
mod types;
mod viewport_render;

/// One-time GPU resource setup for the 3D info pane. Call at app start with
/// `cc.wgpu_render_state`.
pub fn three_d_ensure_renderer(render_state: &eframe::egui_wgpu::RenderState) {
    three_d::ensure_renderer(render_state);
}

use info_pane::{ensure_active_info_pane, show_info_content, show_info_sidebar};
use slice_extraction::{
    BaseOverrideParams, DoseOverlayParams, RegOverlayParams, extract_slice_image,
};
use structure_cache::structure_z_range_mm;
use types::{
    BevRenderMsg, BevState, InfoPaneKind, MaximizedQuadrant, Plane, StructureBuildMsg,
    StructureMaskCache, ViewportState,
};

type PrepareForBuildResult = (
    Vec<RawFrame>,
    Vec<(usize, usize)>,
    Option<(f32, f32, f32)>,
    Option<[f32; 6]>,
    Option<String>,
    Vec<String>, // per-frame SOPInstanceUIDs, same index as frames
);

// ---------------------------------------------------------------------------
// Public types (defined in types.rs, re-exported here)
// ---------------------------------------------------------------------------

pub use types::{
    GeometryItem, GeometryTool, LoadedInstanceRef, MarkerKind, PatientInfo, PendingVolumeMeta,
    PointMarker, RtBundleDisplayInfo, RtDoseSelection,
};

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
/// An alternate background image set that can be swapped in behind the fixed
/// overlays. Displayed by reslicing `volume` onto the reference grid through
/// `to_ref_inv` (reference-patient → this-set-patient).
pub struct BaseImageSet {
    pub label: String,
    pub volume: Arc<ImageVolume>,
    pub iop: [f32; 6],
    pub to_ref_inv: [[f32; 4]; 4],
    pub wc: f64,
    pub ww: f64,
    /// False when no registration relates this set to the overlay frame; the
    /// selector shows it disabled.
    pub placeable: bool,
}

pub struct MprViewer {
    // ── Raw frames, kept for W/L re-application and streaming build ─────────
    frames: Vec<RawFrame>,
    frame_order: Vec<(usize, usize)>,
    frame_sop_uids: Vec<String>,

    // ── Volume ──────────────────────────────────────────────────────────────
    pub volume: Option<Arc<ImageVolume>>,

    // ── Shared display state ─────────────────────────────────────────────────
    /// 3-D cursor in voxel space — single source of truth for all viewports.
    pub cursor: Cursor3D,
    pub window_center: f64,
    pub window_width: f64,
    pub error: Option<String>,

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
    /// Active pane in the sidebar Meta Information section. `None` means the
    /// section is collapsed. Only one meta pane can be open at a time.
    active_meta_pane: Option<InfoPaneKind>,
    rt_plan: Option<RtPlan>,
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
    /// Set when the DVH cache should be discarded (structures or dose changed).
    dvh_dirty: bool,
    /// When `true`, the DVH tooltip sorts entries alphabetically by name.
    /// When `false` (default), sorts by volume fraction at cursor (largest first).
    dvh_sort_alphabetical: bool,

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

    /// Summary info derived from the RT bundle (label + date/time). Shown as
    /// "Plan" and "Date" rows below the patient demographics in the sidebar.
    pub rt_bundle_info: Option<RtBundleDisplayInfo>,

    /// Dose selection state when the RT bundle contains more than one RTDOSE
    /// instance. `None` for non-RT tabs and single-dose bundles.
    pub rt_dose_selection: Option<RtDoseSelection>,
    /// Decoded dose grids by SOP UID so re-selecting doses never re-downloads.
    pub dose_grid_cache: std::collections::HashMap<String, crate::model::DecodedDose>,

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

    // ── Alternate background image sets (registration base swap) ──────────────
    /// Other referenced image sets that can be swapped into the background. The
    /// native (canvas) volume is `selected_base == 0`; alternates are indexed
    /// `1..=alt_bases.len()`.
    pub alt_bases: Vec<BaseImageSet>,
    /// 0 = native `self.volume`; `k` = `alt_bases[k-1]`.
    pub selected_base: usize,
    /// Native window/level, saved when switching to an alternate so it can be
    /// restored on return.
    native_wl: Option<(f64, f64)>,

    /// Texture filter for displayed slice imagery. Controlled via File→Settings.
    pub image_interpolation: ImageInterpolation,

    /// How RT structure contours are drawn. Controlled via File→Settings.
    /// DVH always uses the smoothed mesh regardless of this setting.
    pub contour_display: ContourDisplay,

    /// Show small dots at contour vertices (axial) and computed crossings
    /// (coronal / sagittal) while in raw contour-display mode. Hovering a
    /// dot shows its patient-mm coordinates.
    pub show_contour_vertices: bool,

    /// Pre-blur strength applied to the CT volume when extracting the 3D-pane
    /// skin/bone iso-surfaces. Controlled via File→Settings; a change forces
    /// a fresh iso-surface build.
    pub iso_smoothing: IsoSurfaceSmoothing,

    /// Whether the bone iso-surface is drawn in the 3D pane for CT volumes.
    /// Controlled via File→Settings; the toggle takes effect immediately
    /// (no rebuild required — the bone mesh stays cached on the GPU and is
    /// simply skipped during the paint callback while this is `false`).
    pub show_bone_surface: bool,

    /// Whether treatment beam overlays are drawn in the 3D pane.
    pub show_treatment_beams: bool,
    /// Whether setup beam overlays are drawn in the 3D pane.
    pub show_setup_beams: bool,

    /// Index into `structures` of the contour currently under the cursor in
    /// any of the three MPR viewports. Drives cross-viewport highlight, the
    /// ROI tooltip, and the matching DVH curve highlight. Updated each frame
    /// from the hit-test inside `draw_structure_overlays`.
    pub(super) hovered_structure: Option<usize>,

    /// Which quadrant — axial / coronal / sagittal viewport or info pane — is
    /// currently maximized to cover the whole 2×2 grid. `None` (the default)
    /// means the standard 2×2 layout is showing.
    maximized_quadrant: Option<MaximizedQuadrant>,

    /// When `true` the app should render this viewer full-screen, hiding all
    /// other panels and the OS title bar. Toggled by the button in the
    /// lower-right corner of the viewer.
    pub app_fullscreen: bool,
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
            cursor: Cursor3D::new(0.0, 0.0, 0.0),
            window_center: 0.0,
            window_width: 1.0,
            error: None,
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
            dvh_dirty: true,
            dvh_sort_alphabetical: false,
            markers: Vec::new(),
            geometry_items: Vec::new(),
            active_geometry_tool: GeometryTool::None,
            geometry_drag: None,
            loaded_instances: Vec::new(),
            pending_open_instance: None,
            native_instance_ref: None,
            slice_sop_uids: Vec::new(),
            rt_bundle_info: None,
            rt_dose_selection: None,
            dose_grid_cache: std::collections::HashMap::new(),
            series_description: None,
            series_date: String::new(),
            series_time: String::new(),
            patient,
            active_info_pane: InfoPaneKind::Bev,
            active_meta_pane: None,
            rt_plan: None,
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
            alt_bases: Vec::new(),
            selected_base: 0,
            native_wl: None,
            image_interpolation: crate::config::AppSettings::load_or_default().image_interpolation,
            contour_display: crate::config::AppSettings::load_or_default().contour_display,
            show_contour_vertices: crate::config::AppSettings::load_or_default()
                .show_contour_vertices,
            iso_smoothing: crate::config::AppSettings::load_or_default().iso_smoothing,
            show_bone_surface: crate::config::AppSettings::load_or_default().show_bone_surface,
            show_treatment_beams: true,
            show_setup_beams: false,
            hovered_structure: None,
            maximized_quadrant: None,
            app_fullscreen: false,
        }
    }

    /// Switch between smoothed-mesh and raw-contour display. The mesh cache
    /// stays valid (DVH always uses it); only the overlay drawing path
    /// changes, so no rebuild is needed.
    pub fn set_contour_display(&mut self, mode: ContourDisplay) {
        self.contour_display = mode;
    }

    pub fn set_show_contour_vertices(&mut self, on: bool) {
        self.show_contour_vertices = on;
    }

    /// Update the 3D pane's iso-surface smoothing strength. Forces a fresh
    /// skin/bone build on next paint.
    pub fn set_iso_smoothing(&mut self, mode: IsoSurfaceSmoothing) {
        if self.iso_smoothing == mode {
            return;
        }
        self.iso_smoothing = mode;
        self.three_d_state.invalidate();
    }

    /// Toggle the 3D-pane bone iso-surface. Doesn't invalidate the iso
    /// build — the mesh stays available so re-enabling is instant. The
    /// signature change is picked up by `structure_signature` (via the
    /// upload payload), which bumps the GPU cache generation so the next
    /// paint reflects the new visibility.
    pub fn set_show_bone_surface(&mut self, on: bool) {
        self.show_bone_surface = on;
    }

    /// Change the texture filter used for slice imagery and force a re-upload of
    /// every cached texture so the new filter takes effect on the next frame.
    pub fn set_image_interpolation(&mut self, mode: ImageInterpolation) {
        if self.image_interpolation == mode {
            return;
        }
        self.image_interpolation = mode;
        self.placeholder_tex = None;
        self.bev_state.tex = None;
        self.bev_state.beam_plane_tex = None;
        self.bev_state.invalidate();
        for vp in &mut self.viewports {
            vp.tex = None;
            vp.invalidate();
        }
    }

    fn slice_texture_options(&self) -> TextureOptions {
        match self.image_interpolation {
            ImageInterpolation::Linear => TextureOptions::LINEAR,
            ImageInterpolation::Nearest => TextureOptions::NEAREST,
        }
    }

    // -----------------------------------------------------------------------
    // Frame ingestion (mirrors SeriesViewer API so the worker pipeline is
    // unchanged)
    // -----------------------------------------------------------------------

    pub fn add_frame_with_order(
        &mut self,
        frame: RawFrame,
        instance_order: usize,
        frame_in_instance: usize,
        sop_uid: String,
    ) {
        if matches!(frame, RawFrame::Gray { .. }) {
            self.has_gray_frames = true;
        }
        self.frames.push(frame);
        self.frame_order.push((instance_order, frame_in_instance));
        self.frame_sop_uids.push(sop_uid);
    }

    /// Drain the accumulated frames and order for off-thread volume construction.
    ///
    /// Returns `(frames, order_keys, spacing_mm, iop)`. The caller is responsible for
    /// sorting, building the `ImageVolume`, and handing it back via
    /// [`apply_volume`].
    pub fn prepare_for_build(&mut self) -> PrepareForBuildResult {
        self.building = true;
        let pending = std::mem::take(&mut self.pending);
        (
            std::mem::take(&mut self.frames),
            std::mem::take(&mut self.frame_order),
            pending.spacing_mm,
            pending.iop,
            pending.modality,
            std::mem::take(&mut self.frame_sop_uids),
        )
    }

    /// Authoritative ImageOrientationPatient for the loaded volume, falling
    /// back to the pre-volume staging hint and finally to identity for code
    /// paths that need a usable value before the build completes.
    pub fn iop(&self) -> Option<[f32; 6]> {
        self.volume
            .as_ref()
            .and_then(|v| v.iop)
            .or(self.pending.iop)
    }

    /// Same as [`iop`] but with the identity matrix `[1,0,0,0,1,0]` as the
    /// ultimate fallback so callers can use it unconditionally.
    pub fn iop_or_identity(&self) -> [f32; 6] {
        self.iop().unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    }

    /// Apply a completed volume (built off-thread) and re-centre the cursor.
    pub fn apply_volume(&mut self, volume: ImageVolume) {
        self.building = false;
        self.build_progress = None;
        self.cursor = Cursor3D::centered(
            volume.cols() as u32,
            volume.rows() as u32,
            volume.n_slices(),
        );
        // The volume itself is now the authoritative source for spacing /
        // iop / modality; downstream reads go through `self.iop()` and
        // `self.spacing()` which prefer `self.volume` over the staged
        // `PendingVolumeMeta` hints.
        self.volume = Some(Arc::new(volume));
        self.bev_state.invalidate();
        self.three_d_state.invalidate();
        self.invalidate_structure_cache();
        for vp in &mut self.viewports {
            vp.reset();
        }
        self.refresh_isocenter_markers();
    }

    /// Attach a secondary volume as registration overlay.  Invalidates all viewports.
    pub fn apply_reg_overlay(
        &mut self,
        secondary: ImageVolume,
        iop: [f32; 6],
        reg_matrix_fwd: [[f32; 4]; 4],
        reg_matrix_inv: [[f32; 4]; 4],
        wc: f64,
        ww: f64,
    ) {
        self.reg_secondary = Some(Arc::new(secondary));
        self.reg_secondary_iop = Some(iop);
        self.reg_matrix_fwd = Some(reg_matrix_fwd);
        self.reg_matrix_inv = Some(reg_matrix_inv);
        self.reg_secondary_wc = wc;
        self.reg_secondary_ww = ww;
        for vp in &mut self.viewports {
            vp.invalidate();
        }
    }

    /// Attach the alternate background image sets for this tab (registration base
    /// swap). Resets the selection to the native volume.
    pub fn set_alt_base_sets(&mut self, sets: Vec<BaseImageSet>) {
        self.alt_bases = sets;
        self.selected_base = 0;
    }

    /// Switch the displayed background to base index `idx` (0 = native volume,
    /// `k` = `alt_bases[k-1]`). Overlays and the reference grid are unchanged;
    /// only the background pixels and window/level swap. Unplaceable alternates
    /// are ignored.
    pub fn select_base(&mut self, idx: usize) {
        if idx == self.selected_base {
            return;
        }
        if idx > 0 {
            let Some(alt) = self.alt_bases.get(idx - 1) else {
                return;
            };
            if !alt.placeable {
                return;
            }
            // Save the (possibly user-adjusted) native W/L before leaving it.
            if self.selected_base == 0 {
                self.native_wl = Some((self.window_center, self.window_width));
            }
            self.window_center = alt.wc;
            self.window_width = alt.ww;
        } else {
            // Returning to native: restore its saved W/L.
            if let Some((wc, ww)) = self.native_wl {
                self.window_center = wc;
                self.window_width = ww;
            }
        }
        self.selected_base = idx;
        for vp in &mut self.viewports {
            vp.invalidate();
        }
    }

    pub fn set_structures(&mut self, structures: Vec<Structure3D>) {
        self.structures = structures;
        for (i, s) in self.structures.iter().enumerate() {
            let (z_min, z_max) = structure_z_range_mm(s).unwrap_or((0.0, 0.0));
            match &s.geometry {
                StructureGeometry::Contours(cg) => debug!(
                    "3D structure[{i}] '{}' (contours={}) z_range_mm=[{z_min:.3},{z_max:.3}] source_iop={:?} source_dz={:?}",
                    s.name,
                    cg.contours.len(),
                    cg.sampling_geometry
                        .as_ref()
                        .and_then(|sp| sp.image_orientation),
                    cg.sampling_geometry
                        .as_ref()
                        .and_then(|sp| sp.slice_spacing),
                ),
                StructureGeometry::VoxelMask(mask) => debug!(
                    "3D structure[{i}] '{}' (seg mask dims={:?} spacing={:?}) z_range_mm=[{z_min:.3},{z_max:.3}]",
                    s.name, mask.dims, mask.spacing,
                ),
            }
        }
        self.structure_visibility_touched = vec![false; self.structures.len()];
        self.structure_deferred_large = vec![false; self.structures.len()];
        self.structure_volume_mm3 = vec![None; self.structures.len()];
        self.structure_auto_activate_pending = vec![false; self.structures.len()];
        // DVH selection: start empty, will be filled from the post-deferral
        // visibility on the first `ensure_structure_masks` call (which needs
        // the CT spacing to decide which structures are auto-deferred).
        self.structure_dvh_selected = vec![false; self.structures.len()];
        self.structure_dvh_selection_initialized = false;
        self.invalidate_structure_cache();
    }

    pub fn set_rt_plan(&mut self, plan: RtPlan) {
        self.rt_plan = Some(plan);
        self.bev_state.reset();
        // Sync the BEV/MLC window/level from the main viewer, BUT only if the
        // main viewer already has a meaningful value. With the new viewer
        // constructor defaulting to (0, 1) until auto-window arrives, copying
        // unconditionally would clobber the bev_state's own CT-friendly
        // defaults set by `reset()` (40 / 400) and turn the MLC backdrop into
        // a white rectangle.
        if self.window_width > 1.0 {
            self.bev_state.window_center = self.window_center;
            self.bev_state.window_width = self.window_width;
        }
        self.active_info_pane = InfoPaneKind::MlcView;
        self.refresh_isocenter_markers();
    }

    fn compute_isocenter_markers(&self) -> Vec<PointMarker> {
        let Some(plan) = &self.rt_plan else {
            return Vec::new();
        };
        let Some(vol) = &self.volume else {
            return Vec::new();
        };

        let iop = self.iop_or_identity();
        let col_dir = [iop[0], iop[1], iop[2]];
        let row_dir = [iop[3], iop[4], iop[5]];
        let normal = geometry::cross3(col_dir, row_dir);
        let (dz, dy, dx) = vol.spacing;

        let dose_overlay = self.overlays.iter().find(|o| o.visible);

        // Collect unique patient-space isocenters (< 0.5 mm tolerance per axis).
        let mut unique: Vec<[f32; 3]> = Vec::new();
        for beam in &plan.beams {
            for cp in &beam.control_points {
                let Some(iso) = cp.isocenter_mm else {
                    continue;
                };
                let dup = unique.iter().any(|e| {
                    (iso[0] - e[0]).abs() < 0.5
                        && (iso[1] - e[1]).abs() < 0.5
                        && (iso[2] - e[2]).abs() < 0.5
                });
                if !dup {
                    unique.push(iso);
                }
            }
        }

        unique
            .into_iter()
            .enumerate()
            .map(|(i, iso)| {
                let off = [
                    iso[0] - vol.origin[0],
                    iso[1] - vol.origin[1],
                    iso[2] - vol.origin[2],
                ];

                let xi = (geometry::dot3(off, col_dir) / dx).round() as isize;
                let yi = (geometry::dot3(off, row_dir) / dy).round() as isize;
                let zi = (geometry::dot3(off, normal) / dz).round() as isize;
                let nx = vol.cols() as isize;
                let ny = vol.rows() as isize;
                let nz = vol.n_slices() as isize;
                let hu = if xi >= 0 && xi < nx && yi >= 0 && yi < ny && zi >= 0 && zi < nz {
                    vol.data[[zi as usize, yi as usize, xi as usize]]
                } else {
                    0.0
                };

                // Sample dose at the patient-space isocenter position.
                let dose_gy = dose_overlay.and_then(|ov| {
                    let d_iop = ov.iop;
                    let d_col = [d_iop[0], d_iop[1], d_iop[2]];
                    let d_row = [d_iop[3], d_iop[4], d_iop[5]];
                    let d_nrm = geometry::cross3(d_col, d_row);
                    let (d_dz, d_dy, d_dx) = ov.volume.spacing;
                    let d_orig = ov.volume.origin;
                    let doff = [iso[0] - d_orig[0], iso[1] - d_orig[1], iso[2] - d_orig[2]];
                    let dc = geometry::dot3(doff, d_col) / d_dx;
                    let dr = geometry::dot3(doff, d_row) / d_dy;
                    let dz_f = geometry::dot3(doff, d_nrm) / d_dz;
                    let vnz = ov.volume.n_slices() as f32;
                    let vnr = ov.volume.rows() as f32;
                    let vnc = ov.volume.cols() as f32;
                    if dz_f < 0.0 || dz_f >= vnz || dr < 0.0 || dr >= vnr || dc < 0.0 || dc >= vnc {
                        return None;
                    }
                    Some(slice_extraction::dose_sample_trilinear(
                        &ov.volume, dz_f, dr, dc,
                    ))
                });

                PointMarker {
                    x_mm: iso[0],
                    y_mm: iso[1],
                    z_mm: iso[2],
                    hu,
                    dose_gy,
                    kind: MarkerKind::Isocenter(i + 1),
                }
            })
            .collect()
    }

    pub fn push_overlay(&mut self, overlay: OverlayLayer) {
        self.overlays.push(overlay);
        self.refresh_isocenter_markers();
        self.invalidate_dvh_cache();
    }

    /// Replace the dose-wash overlay (the first `Colormap::Wash` layer, or push
    /// if none exists) and invalidate every consumer of the dose grid. Unlike
    /// [`push_overlay`](Self::push_overlay) this runs long after the initial
    /// load, so the viewports must be invalidated explicitly.
    ///
    /// The colour scale is **never silently re-anchored**: the previous
    /// overlay's stops (including user edits), alpha, visibility, and lower
    /// display threshold carry over. When the new dose exceeds the palette's
    /// top stop (a sum), magenta/white extension stops are appended so the
    /// excess is visible in colours the base scale could not produce; a
    /// smaller dose keeps the base scale (see the Dose pane's rescale button).
    pub fn set_dose_overlay(&mut self, mut overlay: OverlayLayer) {
        match self
            .overlays
            .iter_mut()
            .find(|o| o.colormap == crate::model::Colormap::Wash)
        {
            Some(slot) => {
                // The incoming overlay's display_range.1 is the displayed max.
                let new_max = overlay.display_range.1;
                let mut stops = slot.dose_stops.clone();
                let extended = crate::model::extend_dose_stops(&mut stops, new_max);
                overlay.dose_stops = stops;
                overlay.display_range = (
                    slot.display_range.0,
                    if extended {
                        new_max
                    } else {
                        slot.display_range.1
                    },
                );
                overlay.alpha = slot.alpha;
                overlay.visible = slot.visible;
                *slot = overlay;
            }
            None => self.overlays.push(overlay),
        }
        self.refresh_isocenter_markers();
        self.invalidate_dvh_cache();
        self.invalidate_bev();
        for vp in &mut self.viewports {
            vp.invalidate();
        }
    }

    /// Install the bundle's dose list for the selection UI. `initial_shown`
    /// holds the SOP UIDs being loaded initially; empty means the topology is
    /// ambiguous — nothing is shown and the selection dialog opens.
    pub fn init_dose_selection(
        &mut self,
        available: Vec<crate::model::RtDoseInfo>,
        initial_shown: &[String],
        as_primary: bool,
    ) {
        if available.len() < 2 {
            self.rt_dose_selection = None;
            return;
        }
        let topology = crate::model::classify_plan_doses(&available);
        let shown: Vec<bool> = available
            .iter()
            .map(|d| initial_shown.contains(&d.sop_uid))
            .collect();
        let ambiguous = initial_shown.is_empty();
        self.rt_dose_selection = Some(RtDoseSelection {
            staged: shown.clone(),
            shown,
            available,
            topology,
            dialog_open: ambiguous,
            loading: !ambiguous,
            as_primary,
            pending_apply: None,
        });
    }

    /// Modal-style dialog for choosing which RT Dose(s) to display. One
    /// selection is shown directly; several are shown as a voxel-wise sum.
    fn show_dose_selection_dialog(&mut self, ctx: &egui::Context) {
        let Some(sel) = self.rt_dose_selection.as_mut() else {
            return;
        };
        if !sel.dialog_open {
            return;
        }

        // Display order: PLAN-family first, then BEAM by beam number, then the
        // rest — display-only; `available` indices stay authoritative.
        let mut order: Vec<usize> = (0..sel.available.len()).collect();
        order.sort_by_key(|&i| {
            let d = &sel.available[i];
            let class = if d.is_plan_family() {
                0
            } else if d.dose_summation_type.eq_ignore_ascii_case("BEAM") {
                1
            } else {
                2
            };
            (class, d.referenced_beam_number.unwrap_or(i32::MAX), i)
        });

        // Snapshot + deferred-changes: mutate a staged copy inside the closure.
        let mut staged = sel.staged.clone();
        let mut apply = false;
        let mut cancel = false;

        egui::Window::new("Select RT Doses")
            .id(egui::Id::new("rt_dose_select_dialog"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(420.0);

                // Topology context line.
                let plan_count = sel.available.iter().filter(|d| d.is_plan_family()).count();
                match sel.topology {
                    crate::model::PlanDoseTopology::Overlapping if plan_count >= 2 => {
                        let identical = sel
                            .available
                            .iter()
                            .filter(|d| d.is_plan_family())
                            .collect::<Vec<_>>()
                            .windows(2)
                            .all(|w| crate::model::extents_identical(w[0], w[1], 1.0));
                        let msg = if identical {
                            "These PLAN doses cover the same region — they are likely \
                             alternative calculations. Select one, or sum explicitly."
                        } else {
                            "These PLAN doses overlap; an automatic composite is not \
                             possible. Choose which to display."
                        };
                        ui.label(RichText::new(msg).small());
                        ui.add_space(4.0);
                    }
                    crate::model::PlanDoseTopology::DisjointTiles => {
                        ui.label(
                            RichText::new(
                                "These PLAN doses tile disjoint regions; their sum is a \
                                 lossless composite.",
                            )
                            .small(),
                        );
                        ui.add_space(4.0);
                    }
                    _ => {}
                }

                // Checkbox list.
                egui::ScrollArea::vertical()
                    .id_salt("rt_dose_select_list")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for &i in &order {
                            let label = sel.available[i].selection_label();
                            ui.checkbox(&mut staged[i], label);
                        }
                    });

                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "One selection is shown directly; multiple selections are shown \
                         as a voxel-wise sum.",
                    )
                    .small()
                    .color(Color32::GRAY),
                );

                // Live warnings on the staged set.
                let staged_doses: Vec<&crate::model::RtDoseInfo> = sel
                    .available
                    .iter()
                    .zip(&staged)
                    .filter(|&(_, &s)| s)
                    .map(|(d, _)| d)
                    .collect();
                let n_staged = staged_doses.len();

                let mixes_plan_beam = staged_doses.iter().any(|d| d.is_plan_family())
                    && staged_doses.iter().any(|d| !d.is_plan_family());
                let staged_plans: Vec<&&crate::model::RtDoseInfo> =
                    staged_doses.iter().filter(|d| d.is_plan_family()).collect();
                let plan_overlap = (0..staged_plans.len()).any(|i| {
                    (i + 1..staged_plans.len())
                        .any(|j| crate::model::extents_overlap(staged_plans[i], staged_plans[j]))
                });
                let for_conflict = {
                    let mut fo_refs = staged_doses
                        .iter()
                        .map(|d| d.frame_of_reference_uid.as_str())
                        .filter(|f| !f.is_empty());
                    let first = fo_refs.next();
                    first.is_some_and(|f| fo_refs.any(|g| g != f))
                };

                const WARN: Color32 = Color32::from_rgb(230, 160, 30);
                const ERR: Color32 = Color32::from_rgb(220, 80, 80);
                if n_staged > 1 && mixes_plan_beam {
                    ui.label(
                        RichText::new(
                            "⚠ Mixing PLAN and BEAM doses — the sum may double-count dose.",
                        )
                        .small()
                        .color(WARN),
                    );
                }
                if n_staged > 1 && plan_overlap {
                    ui.label(
                        RichText::new(
                            "⚠ Overlapping PLAN doses — the sum double-counts dose in the \
                             overlap region.",
                        )
                        .small()
                        .color(WARN),
                    );
                }
                if for_conflict {
                    ui.label(
                        RichText::new("✗ Doses in different frames of reference cannot be summed.")
                            .small()
                            .color(ERR),
                    );
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let can_apply =
                        n_staged >= 1 && staged != sel.shown && !sel.loading && !for_conflict;
                    if ui
                        .add_enabled(can_apply, egui::Button::new("Apply"))
                        .clicked()
                    {
                        apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                    if sel.loading {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(RichText::new("Loading dose…").small().color(Color32::GRAY));
                    }
                });
            });

        sel.staged = staged;
        if apply {
            let indices: Vec<usize> = sel
                .staged
                .iter()
                .enumerate()
                .filter(|&(_, &s)| s)
                .map(|(i, _)| i)
                .collect();
            sel.pending_apply = Some(indices);
            sel.loading = true;
            sel.dialog_open = false;
        } else if cancel {
            sel.dialog_open = false;
        }
    }

    fn invalidate_dvh_cache(&mut self) {
        self.dvh_cache.clear();
        self.dvh_dirty = true;
    }

    /// Lazily fill `dvh_cache` for every visible structure whose mesh is ready,
    /// using the dose overlay at `dose_idx`. Idempotent and cheap when nothing
    /// has changed.
    pub(super) fn ensure_dvh_cache(&mut self, dose_idx: usize) {
        let n = self.structures.len();
        if self.dvh_dirty {
            self.dvh_cache.clear();
            self.dvh_cache.resize_with(n, || None);
            self.dvh_dirty = false;
        } else if self.dvh_cache.len() != n {
            self.dvh_cache.resize_with(n, || None);
        }

        let Some(overlay) = self.overlays.get(dose_idx) else {
            return;
        };
        let Some(cache) = self.structure_masks.as_ref() else {
            return;
        };
        let dose_volume = Arc::clone(&overlay.volume);
        let dose_iop = overlay.iop;
        // RT structure contours are stored relative to the CT volume origin
        // (see `rtstruct_worker::materialize_structures`). Pass the CT origin
        // so DVH dose voxel positions land in the same frame as the mesh.
        let mesh_frame_origin = self.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);

        for si in 0..n {
            if !self
                .structure_dvh_selected
                .get(si)
                .copied()
                .unwrap_or(false)
            {
                continue;
            }
            if self.dvh_cache[si].is_some() {
                continue;
            }
            let Some(mesh) = cache.per_structure.get(si).and_then(|m| m.as_ref()) else {
                continue;
            };
            let d = dvh::compute_dvh(mesh, &dose_volume, dose_iop, mesh_frame_origin);
            self.dvh_cache[si] = Some(d);
        }
    }

    fn refresh_isocenter_markers(&mut self) {
        let user_markers: Vec<PointMarker> = self
            .markers
            .drain(..)
            .filter(|m| matches!(m.kind, MarkerKind::UserDefined))
            .collect();
        let mut iso_markers = self.compute_isocenter_markers();
        iso_markers.extend(user_markers);
        self.markers = iso_markers;
    }

    fn invalidate_bev(&mut self) {
        self.bev_state.invalidate();
    }

    pub(super) fn active_beam(&self) -> Option<&crate::model::RtPlanBeam> {
        self.rt_plan
            .as_ref()
            .and_then(|plan| plan.beams.get(self.bev_state.active_beam))
    }

    pub(super) fn active_control_point(&self) -> Option<&crate::model::RtControlPoint> {
        self.active_beam()
            .and_then(|beam| beam.control_points.get(self.bev_state.active_control_point))
    }

    pub(super) fn set_active_beam(&mut self, beam_index: usize) {
        let Some(plan) = self.rt_plan.as_ref() else {
            return;
        };
        let max_index = plan.beams.len().saturating_sub(1);
        let beam_index = beam_index.min(max_index);
        if self.bev_state.active_beam != beam_index {
            self.bev_state.active_beam = beam_index;
            self.bev_state.active_control_point = 0;
            self.bev_state.base_extent_mm = 150.0;
            self.bev_state.invalidate();
        }
    }

    pub(super) fn step_bev_control_point(&mut self, delta: i32) {
        let Some(beam) = self.active_beam() else {
            return;
        };
        let max_index = beam.control_points.len().saturating_sub(1) as i32;
        let next =
            (self.bev_state.active_control_point as i32 + delta).clamp(0, max_index) as usize;
        if self.bev_state.active_control_point != next {
            self.bev_state.active_control_point = next;
            self.bev_state.invalidate();
        }
    }

    pub(super) fn zoom_bev(&mut self, scroll_delta: f32) {
        if scroll_delta == 0.0 {
            return;
        }
        self.bev_state.zoom = (self.bev_state.zoom * (1.0 + scroll_delta * 0.1)).clamp(0.1, 20.0);
        self.bev_state.invalidate();
    }

    pub(super) fn adjust_bev_windowing(&mut self, delta_x: f32, delta_y: f32) {
        if delta_x == 0.0 && delta_y == 0.0 {
            return;
        }
        self.bev_state.window_width = (self.bev_state.window_width + delta_x as f64 * 2.0).max(1.0);
        self.bev_state.window_center -= delta_y as f64 * 2.0;
        self.bev_state.invalidate();
    }

    pub(super) fn ensure_bev_texture(&mut self, ctx: &egui::Context, size_px: usize) {
        if let Some(rx) = &self.bev_state.pending
            && let Ok(BevRenderMsg { image, extent_mm }) = rx.try_recv()
        {
            self.bev_state.tex =
                Some(ctx.load_texture("mpr_bev", image, self.slice_texture_options()));
            self.bev_state.extent_mm = extent_mm;
            self.bev_state.pending = None;
        }

        let Some(vol) = self.volume.as_ref().map(Arc::clone) else {
            return;
        };
        let Some(beam) = self.active_beam().cloned() else {
            return;
        };
        let Some(control_point) = self.active_control_point().cloned() else {
            return;
        };

        let size_px = size_px.max(128);
        if self.bev_state.requested_size_px != size_px {
            self.bev_state.requested_size_px = size_px;
            self.bev_state.invalidate();
        }
        if !self.bev_state.dirty || self.bev_state.pending.is_some() {
            if self.bev_state.pending.is_some() {
                ctx.request_repaint();
            }
            return;
        }

        let iop = self.iop_or_identity();
        let base_extent_mm = bev::beam_extent_mm(&beam, &vol, iop);
        self.bev_state.base_extent_mm = base_extent_mm;
        let render_extent_mm = (base_extent_mm / self.bev_state.zoom.max(0.1)).max(5.0);
        let wc = self.bev_state.window_center;
        let ww = self.bev_state.window_width;
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        self.bev_state.pending = Some(rx);
        self.bev_state.dirty = false;
        rayon::spawn(move || {
            let result = bev::render_bev_image(
                &vol,
                iop,
                &beam,
                &control_point,
                wc,
                ww,
                size_px,
                render_extent_mm,
            );
            let _ = tx.send(BevRenderMsg {
                image: result.image,
                extent_mm: result.extent_mm,
            });
            ctx2.request_repaint();
        });
    }

    pub(super) fn ensure_beam_plane_texture(
        &mut self,
        ctx: &egui::Context,
        size_px: usize,
        view_extent: f32,
    ) {
        if let Some(rx) = &self.bev_state.beam_plane_pending
            && let Ok(BevRenderMsg { image, extent_mm }) = rx.try_recv()
        {
            self.bev_state.beam_plane_tex =
                Some(ctx.load_texture("mpr_beam_plane", image, self.slice_texture_options()));
            self.bev_state.beam_plane_extent_mm = extent_mm;
            self.bev_state.beam_plane_pending = None;
        }

        let Some(vol) = self.volume.as_ref().map(Arc::clone) else {
            return;
        };
        let Some(beam) = self.active_beam().cloned() else {
            return;
        };
        let Some(cp) = self.active_control_point().cloned() else {
            return;
        };

        let size_px = size_px.max(64);
        if self.bev_state.beam_plane_size_px != size_px {
            self.bev_state.beam_plane_size_px = size_px;
            self.bev_state.beam_plane_dirty = true;
        }
        if (self.bev_state.beam_plane_extent_mm - view_extent).abs() > 0.5 {
            self.bev_state.beam_plane_dirty = true;
        }

        // Dose wash: snapshot the first visible overlay so it can be reconstructed
        // in the beam plane alongside the CT. Re-render the slice when the dose
        // changes (show/hide, alpha, display range, or the dose volume itself).
        let dose_snapshot: Option<DoseOverlayParams> = self
            .overlays
            .iter()
            .find(|o| o.visible)
            .map(|o| DoseOverlayParams {
                volume: Arc::clone(&o.volume),
                iop: o.iop,
                alpha: o.alpha,
                display_range: o.display_range,
                colormap: o.colormap,
                dose_stops: Arc::new(o.dose_stops.clone()),
            });
        let dose_sig = dose_snapshot.as_ref().map_or(0u64, |d| {
            let mut h = Arc::as_ptr(&d.volume) as u64;
            h ^= (d.alpha.to_bits() as u64).rotate_left(1);
            h ^= (d.display_range.0.to_bits() as u64).rotate_left(17);
            h ^= (d.display_range.1.to_bits() as u64).rotate_left(31);
            h ^= (d.dose_stops.len() as u64).rotate_left(43);
            h
        });
        if self.bev_state.beam_plane_dose_sig != dose_sig {
            self.bev_state.beam_plane_dose_sig = dose_sig;
            self.bev_state.beam_plane_dirty = true;
        }

        if !self.bev_state.beam_plane_dirty || self.bev_state.beam_plane_pending.is_some() {
            if self.bev_state.beam_plane_pending.is_some() {
                ctx.request_repaint();
            }
            return;
        }

        let iop = self.iop_or_identity();
        let wc = self.bev_state.window_center;
        let ww = self.bev_state.window_width;
        let (tx, rx) = mpsc::channel::<BevRenderMsg>();
        let ctx2 = ctx.clone();
        self.bev_state.beam_plane_pending = Some(rx);
        self.bev_state.beam_plane_dirty = false;
        rayon::spawn(move || {
            let image = bev::render_beam_plane_slice(
                &vol,
                iop,
                &beam,
                &cp,
                wc,
                ww,
                size_px,
                view_extent,
                dose_snapshot.as_ref(),
            );
            let _ = tx.send(BevRenderMsg {
                image,
                extent_mm: view_extent,
            });
            ctx2.request_repaint();
        });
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
                match (
                    &self.reg_secondary,
                    self.reg_secondary_iop,
                    self.reg_matrix_inv,
                ) {
                    (Some(sec), Some(sec_iop), Some(matrix_inv)) => Some(RegOverlayParams {
                        secondary_vol: Arc::clone(sec),
                        secondary_iop: sec_iop,
                        matrix_inv,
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

            // Dose-wash: snapshot the first visible overlay (if any).
            // Arc::clone is cheap — no voxel data copied per frame.
            let dose_snapshot: Option<DoseOverlayParams> = self
                .overlays
                .iter()
                .find(|o| o.visible)
                .map(|o| DoseOverlayParams {
                    volume: Arc::clone(&o.volume),
                    iop: o.iop,
                    alpha: o.alpha,
                    display_range: o.display_range,
                    colormap: o.colormap,
                    dose_stops: Arc::new(o.dose_stops.clone()),
                });
            let dose_arc: Arc<Option<DoseOverlayParams>> = Arc::new(dose_snapshot);

            // Base-image override: when an alternate set is selected, its pixels
            // fill the background (resampled onto the reference grid).
            let base_snapshot: Option<BaseOverrideParams> = (self.selected_base > 0)
                .then(|| self.alt_bases.get(self.selected_base - 1))
                .flatten()
                .filter(|b| b.placeable)
                .map(|b| BaseOverrideParams {
                    volume: Arc::clone(&b.volume),
                    iop: b.iop,
                    matrix_inv: b.to_ref_inv,
                });
            let base_arc: Arc<Option<BaseOverrideParams>> = Arc::new(base_snapshot);
            let zoom = self.zoom;

            let mut any_pending = false;
            let slice_tex_opts = self.slice_texture_options();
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
                    let dose_arc = Arc::clone(&dose_arc);
                    let base_arc = Arc::clone(&base_arc);
                    rayon::spawn(move || {
                        let img = extract_slice_image(
                            &vol,
                            primary_iop,
                            cursor,
                            plane,
                            wc,
                            ww,
                            zoom,
                            ov_arc.as_ref().as_ref(),
                            dose_arc.as_ref().as_ref(),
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

        let spacing: (f32, f32, f32) = self
            .volume
            .as_ref()
            .map(|v| v.spacing)
            .unwrap_or((1.0, 1.0, 1.0));

        if let Some((nz, ny, nx)) = vol_dims {
            self.ensure_structure_masks((nz, ny, nx), spacing, ui.ctx());
        }

        // ── Ctrl + scroll → zoom all viewports ───────────────────────────────
        ui.ctx().options_mut(|o| o.zoom_with_keyboard = false);

        let ctrl_scroll: f32 = ui.input(|i| {
            let hover_pos = i.pointer.hover_pos().unwrap_or_default();
            if !avail.contains(hover_pos) {
                return 0.0;
            }
            // Custom-GPU info panes (BEV / MLC / 3D) handle their own
            // Ctrl+scroll zoom; don't also drive the MPR zoom when the cursor
            // is over them. The check covers both normal and maximized layout
            // because `info_content_rect` already expands when maximized.
            if info_visible
                && (self.active_info_pane == InfoPaneKind::Bev
                    || self.active_info_pane == InfoPaneKind::MlcView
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
            self.zoom = (self.zoom * (1.0 + ctrl_scroll * 0.1)).clamp(0.05, 20.0);
        }

        // ── Per-viewport render + input ───────────────────────────────────────
        let (mut dirty, next_hover, cursor_in_any_viewport) =
            viewport_render::render_viewport_cells(
                self, ui, vol_dims, spacing, vp_rects, vp_visible,
            );
        self.hovered_structure = if cursor_in_any_viewport {
            next_hover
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
            show_info_content(self, &mut child, vol_dims, spacing, &mut dirty);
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
            show_info_sidebar(self, &mut child, vol_dims, spacing, &mut dirty);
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

        // ── App-level fullscreen toggle (lower-right of the whole viewer) ─────
        // Added last so it sits on top of everything else in the hit-test order.
        {
            const BTN_SIZE: f32 = 22.0;
            const BTN_PAD: f32 = 6.0;
            let btn_rect = egui::Rect::from_min_size(
                egui::Pos2::new(
                    avail.max.x - BTN_SIZE - BTN_PAD,
                    avail.max.y - BTN_SIZE - BTN_PAD,
                ),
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

/// Format a DICOM DS patient name (e.g. `"SMITH^JOHN^A"`) for display.
/// Replaces `^` separators with spaces and trims trailing whitespace.
pub(super) fn format_patient_name(raw: &str) -> String {
    let formatted = raw.replace('^', " ");
    formatted.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Format a raw DICOM date string `YYYYMMDD` as `DD.MM.YYYY`.
/// Returns the original string unchanged if it doesn't match the expected length.
pub(super) fn format_dicom_date(raw: &str) -> String {
    let s = raw.trim();
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) {
        format!("{}.{}.{}", &s[6..8], &s[4..6], &s[0..4])
    } else {
        s.to_owned()
    }
}
