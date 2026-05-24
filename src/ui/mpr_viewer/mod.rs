use log::debug;
use egui::{
    Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};

use std::sync::{mpsc, Arc};

use crate::config::{ContourDisplay, ImageInterpolation, IsoSurfaceSmoothing};
use crate::model::{
    frame_to_color_image, Cursor3D, ImageVolume, OverlayLayer, RawFrame, RtPlan, RtStructure,
};

mod bev;
mod dvh;
mod geometry;
mod info_pane;
mod types;
mod slice_extraction;
mod structure_cache;
mod structure_mesh;
mod three_d;

/// One-time GPU resource setup for the 3D info pane. Call at app start with
/// `cc.wgpu_render_state`.
pub fn three_d_ensure_renderer(render_state: &eframe::egui_wgpu::RenderState) {
    three_d::ensure_renderer(render_state);
}

use info_pane::{ensure_active_info_pane, show_info_content, show_info_sidebar};
use types::{
    BevRenderMsg, BevState, InfoPaneKind, MaximizedQuadrant, PaneDirtyFlags, Plane, ViewportState,
    StructureMaskCache, StructureBuildMsg,
    DEFER_LARGE_ROI_VOXEL_THRESHOLD,
};
use slice_extraction::{
    extract_slice_image, fit_scale_phys, in_plane_cursor_mm,
    plane_phys_size, DoseOverlayParams, RegOverlayParams,
};
use structure_cache::{
    build_structure_slice_cache_with_progress, draw_structure_overlays,
    estimate_structure_voxel_volume, structure_z_range_mm,
};

type PrepareForBuildResult = (
    Vec<RawFrame>,
    Vec<(usize, usize)>,
    Option<(f32, f32, f32)>,
    Option<[f32; 6]>,
    Option<String>,
);

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Distinguishes user-placed markers from plan-derived isocenter markers.
#[derive(Clone)]
pub enum MarkerKind {
    UserDefined,
    /// 1-based isocenter index (plan may have more than one unique isocenter).
    Isocenter(usize),
}

/// Patient demographics shown in the MPR info pane. Bundled into one struct
/// so each new tab can populate them with a single field assignment instead
/// of four copy-paste lines.
#[derive(Clone, Debug, Default)]
pub struct PatientInfo {
    pub name: String,
    pub id: String,
    /// Raw DICOM date string (YYYYMMDD).
    pub birth_date: String,
    pub sex: String,
}

/// Per-volume metadata staged during the streaming-build phase.
///
/// Workers send `SeriesViewerSpacing` / `SeriesViewerIop` / `SeriesViewerModality`
/// messages as soon as the first instance is decoded — well before the volume
/// is finished building. Those messages land here. When the build thread runs
/// (`prepare_for_build` → `ImageVolume::build`), it drains this struct and
/// attaches the values to the resulting `ImageVolume`, after which the
/// authoritative source for spacing / iop / modality is the volume itself.
#[derive(Clone, Debug, Default)]
pub struct PendingVolumeMeta {
    pub spacing_mm: Option<(f32, f32, f32)>,
    pub iop: Option<[f32; 6]>,
    pub modality: Option<String>,
}

/// A point marker — either placed by the user via double-click or derived from
/// an RT plan isocenter.
///
/// Coordinates are in millimetres in voxel space.  The `hu` field holds the
/// Hounsfield value sampled at the voxel.  Additional per-point values (e.g.
/// dose in Gy) can be added here when the corresponding overlays are available.
#[derive(Clone)]
pub struct PointMarker {
    pub x_mm:    f32,
    pub y_mm:    f32,
    pub z_mm:    f32,
    pub hu:      f32,
    /// Dose value sampled from the first visible overlay at click time, if present.
    pub dose_gy: Option<f32>,
    pub kind:    MarkerKind,
}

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
    frames:      Vec<RawFrame>,
    frame_order: Vec<(usize, usize)>,

    // ── Volume ──────────────────────────────────────────────────────────────
    pub volume: Option<Arc<ImageVolume>>,

    // ── Shared display state ─────────────────────────────────────────────────
    /// 3-D cursor in voxel space — single source of truth for all viewports.
    pub cursor:        Cursor3D,
    pub window_center: f64,
    pub window_width:  f64,
    pub error:         Option<String>,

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
    pub structures: Vec<RtStructure>,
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

    // ── Registration overlay (optional) ──────────────────────────────────────
    /// Secondary series volume to overlay (resampled into primary space).
    pub reg_secondary:      Option<Arc<ImageVolume>>,
    /// ImageOrientationPatient of the secondary series.
    pub reg_secondary_iop:  Option<[f32; 6]>,
    /// Secondary→primary 4×4 matrix (forward direction).
    pub reg_matrix_fwd:     Option<[[f32; 4]; 4]>,
    /// Primary→secondary 4×4 matrix (inverse; used for per-pixel lookup).
    pub reg_matrix_inv:     Option<[[f32; 4]; 4]>,
    /// 0 = primary only (blue), 1 = secondary only (amber).
    pub reg_blend:          f32,
    pub reg_show_primary:   bool,
    pub reg_show_secondary: bool,
    pub reg_secondary_wc:   f64,
    pub reg_secondary_ww:   f64,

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
            frames:      Vec::new(),
            frame_order: Vec::new(),
            volume:      None,
            cursor:      Cursor3D::new(0.0, 0.0, 0.0),
            window_center: 0.0,
            window_width:  1.0,
            error:       None,
            viewports: [
                ViewportState::new(Plane::Axial),
                ViewportState::new(Plane::Coronal),
                ViewportState::new(Plane::Sagittal),
            ],
            pending:         PendingVolumeMeta::default(),
            build_progress:  None,
            building:        false,
            has_gray_frames: false,
            placeholder_tex: None,
            zoom:            1.0,
            overlays:    Vec::new(),
            structures:  Vec::new(),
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
            markers:     Vec::new(),
            patient,
            active_info_pane: InfoPaneKind::Bev,
            rt_plan: None,
            bev_state: BevState::new(),
            three_d_state: three_d::ThreeDState::new(),
            reg_secondary:      None,
            reg_secondary_iop:  None,
            reg_matrix_fwd:     None,
            reg_matrix_inv:     None,
            reg_blend:          0.5,
            reg_show_primary:   true,
            reg_show_secondary: true,
            reg_secondary_wc:   128.0,
            reg_secondary_ww:   256.0,
            image_interpolation: crate::config::AppSettings::load_or_default().image_interpolation,
            contour_display: crate::config::AppSettings::load_or_default().contour_display,
            show_contour_vertices: crate::config::AppSettings::load_or_default().show_contour_vertices,
            iso_smoothing: crate::config::AppSettings::load_or_default().iso_smoothing,
            show_bone_surface: crate::config::AppSettings::load_or_default().show_bone_surface,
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
            ImageInterpolation::Linear  => TextureOptions::LINEAR,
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
    ) {
        if matches!(frame, RawFrame::Gray { .. }) {
            self.has_gray_frames = true;
        }
        self.frames.push(frame);
        self.frame_order.push((instance_order, frame_in_instance));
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

    /// Authoritative voxel spacing for the loaded volume; falls back to the
    /// pre-volume staging hint. Returns `None` when neither is available.
    #[allow(dead_code)]
    pub fn spacing(&self) -> Option<(f32, f32, f32)> {
        self.volume
            .as_ref()
            .map(|v| v.spacing)
            .or(self.pending.spacing_mm)
    }

    /// Same as [`iop`] but with the identity matrix `[1,0,0,0,1,0]` as the
    /// ultimate fallback so callers can use it unconditionally.
    pub fn iop_or_identity(&self) -> [f32; 6] {
        self.iop().unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    }

    /// Apply a completed volume (built off-thread) and re-centre the cursor.
    pub fn apply_volume(&mut self, volume: ImageVolume) {
        self.building       = false;
        self.build_progress = None;
        self.cursor = Cursor3D::centered(
            volume.cols()     as u32,
            volume.rows()     as u32,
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
        iop:            [f32; 6],
        reg_matrix_fwd: [[f32; 4]; 4],
        reg_matrix_inv: [[f32; 4]; 4],
        wc:  f64,
        ww:  f64,
    ) {
        self.reg_secondary     = Some(Arc::new(secondary));
        self.reg_secondary_iop = Some(iop);
        self.reg_matrix_fwd    = Some(reg_matrix_fwd);
        self.reg_matrix_inv    = Some(reg_matrix_inv);
        self.reg_secondary_wc  = wc;
        self.reg_secondary_ww  = ww;
        for vp in &mut self.viewports {
            vp.invalidate();
        }
    }

    pub fn set_structures(&mut self, structures: Vec<RtStructure>) {
        self.structures = structures;
        for (i, s) in self.structures.iter().enumerate() {
            let (z_min, z_max) = structure_z_range_mm(s).unwrap_or((0.0, 0.0));
            debug!(
                "RTSTRUCT ROI[{i}] '{}' contours={} z_range_mm=[{z_min:.3},{z_max:.3}] source_iop={:?} source_dz={:?}",
                s.name,
                s.contours.len(),
                s.sampling_geometry.as_ref().and_then(|sp| sp.image_orientation),
                s.sampling_geometry.as_ref().and_then(|sp| sp.slice_spacing),
            );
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
        let Some(plan) = &self.rt_plan else { return Vec::new(); };
        let Some(vol)  = &self.volume  else { return Vec::new(); };

        let iop = self.iop_or_identity();
        let col_dir = [iop[0], iop[1], iop[2]];
        let row_dir = [iop[3], iop[4], iop[5]];
        let normal  = geometry::cross3(col_dir, row_dir);
        let (dz, dy, dx) = vol.spacing;

        let dose_overlay = self.overlays.iter().find(|o| o.visible);

        // Collect unique patient-space isocenters (< 0.5 mm tolerance per axis).
        let mut unique: Vec<[f32; 3]> = Vec::new();
        for beam in &plan.beams {
            for cp in &beam.control_points {
                let Some(iso) = cp.isocenter_mm else { continue; };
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
                let x_mm = geometry::dot3(off, col_dir);
                let y_mm = geometry::dot3(off, row_dir);
                let z_mm = geometry::dot3(off, normal);

                let xi = (x_mm / dx).round() as isize;
                let yi = (y_mm / dy).round() as isize;
                let zi = (z_mm / dz).round() as isize;
                let nx = vol.cols()     as isize;
                let ny = vol.rows()     as isize;
                let nz = vol.n_slices() as isize;
                let hu = if xi >= 0 && xi < nx && yi >= 0 && yi < ny && zi >= 0 && zi < nz {
                    vol.data[[zi as usize, yi as usize, xi as usize]]
                } else {
                    0.0
                };

                // Sample dose at the patient-space isocenter position.
                let dose_gy = dose_overlay.and_then(|ov| {
                    let d_iop  = ov.iop;
                    let d_col  = [d_iop[0], d_iop[1], d_iop[2]];
                    let d_row  = [d_iop[3], d_iop[4], d_iop[5]];
                    let d_nrm  = geometry::cross3(d_col, d_row);
                    let (d_dz, d_dy, d_dx) = ov.volume.spacing;
                    let d_orig = ov.volume.origin;
                    let doff   = [iso[0] - d_orig[0], iso[1] - d_orig[1], iso[2] - d_orig[2]];
                    let dc     = geometry::dot3(doff, d_col) / d_dx;
                    let dr     = geometry::dot3(doff, d_row) / d_dy;
                    let dz_f   = geometry::dot3(doff, d_nrm) / d_dz;
                    let vnz = ov.volume.n_slices() as f32;
                    let vnr = ov.volume.rows()     as f32;
                    let vnc = ov.volume.cols()     as f32;
                    if dz_f < 0.0 || dz_f >= vnz || dr < 0.0 || dr >= vnr || dc < 0.0 || dc >= vnc {
                        return None;
                    }
                    Some(slice_extraction::dose_sample_trilinear(&ov.volume, dz_f, dr, dc))
                });

                PointMarker { x_mm, y_mm, z_mm, hu, dose_gy, kind: MarkerKind::Isocenter(i + 1) }
            })
            .collect()
    }

    pub fn push_overlay(&mut self, overlay: OverlayLayer) {
        self.overlays.push(overlay);
        self.refresh_isocenter_markers();
        self.invalidate_dvh_cache();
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

        let Some(overlay) = self.overlays.get(dose_idx) else { return; };
        let Some(cache) = self.structure_masks.as_ref() else { return; };
        let dose_volume = Arc::clone(&overlay.volume);
        let dose_iop = overlay.iop;
        // RT structure contours are stored relative to the CT volume origin
        // (see `rtstruct_worker::materialize_structures`). Pass the CT origin
        // so DVH dose voxel positions land in the same frame as the mesh.
        let mesh_frame_origin = self.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);

        for si in 0..n {
            if !self.structure_dvh_selected.get(si).copied().unwrap_or(false) {
                continue;
            }
            if self.dvh_cache[si].is_some() {
                continue;
            }
            let Some(mesh) = cache.per_structure.get(si).and_then(|m| m.as_ref()) else { continue; };
            let d = dvh::compute_dvh(mesh, &dose_volume, dose_iop, mesh_frame_origin);
            self.dvh_cache[si] = Some(d);
        }
    }

    fn refresh_isocenter_markers(&mut self) {
        let user_markers: Vec<PointMarker> = self.markers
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
        let Some(plan) = self.rt_plan.as_ref() else { return; };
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
        let Some(beam) = self.active_beam() else { return; };
        let max_index = beam.control_points.len().saturating_sub(1) as i32;
        let next = (self.bev_state.active_control_point as i32 + delta).clamp(0, max_index) as usize;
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
        if let Some(rx) = &self.bev_state.pending {
            if let Ok(BevRenderMsg { image, extent_mm }) = rx.try_recv() {
                self.bev_state.tex = Some(ctx.load_texture("mpr_bev", image, self.slice_texture_options()));
                self.bev_state.extent_mm = extent_mm;
                self.bev_state.pending = None;
            }
        }

        let Some(vol) = self.volume.as_ref().map(Arc::clone) else { return; };
    let Some(beam) = self.active_beam().cloned() else { return; };
        let Some(control_point) = self.active_control_point().cloned() else { return; };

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
        if let Some(rx) = &self.bev_state.beam_plane_pending {
            if let Ok(BevRenderMsg { image, extent_mm }) = rx.try_recv() {
                self.bev_state.beam_plane_tex = Some(
                    ctx.load_texture("mpr_beam_plane", image, self.slice_texture_options()),
                );
                self.bev_state.beam_plane_extent_mm = extent_mm;
                self.bev_state.beam_plane_pending = None;
            }
        }

        let Some(vol) = self.volume.as_ref().map(Arc::clone) else { return; };
        let Some(beam) = self.active_beam().cloned() else { return; };
        let Some(cp) = self.active_control_point().cloned() else { return; };

        let size_px = size_px.max(64);
        if self.bev_state.beam_plane_size_px != size_px {
            self.bev_state.beam_plane_size_px = size_px;
            self.bev_state.beam_plane_dirty = true;
        }
        if (self.bev_state.beam_plane_extent_mm - view_extent).abs() > 0.5 {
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
            let image = bev::render_beam_plane_slice(&vol, iop, &beam, &cp, wc, ww, size_px, view_extent);
            let _ = tx.send(BevRenderMsg { image, extent_mm: view_extent });
            ctx2.request_repaint();
        });
    }

    fn invalidate_structure_cache(&mut self) {
        self.structure_masks = None;
        self.request_structure_cache_rebuild();
        self.invalidate_dvh_cache();
    }

    fn request_structure_cache_rebuild(&mut self) {
        self.structure_masks_dirty = true;
        self.structure_masks_pending = None;
        self.structure_build_progress = None;
        self.structure_build_generation = self.structure_build_generation.wrapping_add(1);
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` while the background volume build is in progress
    /// (frames have been drained but `volume` is not yet set).
    pub fn is_building(&self) -> bool {
        self.building
    }

    // -----------------------------------------------------------------------
    // Partial layout shown while the volume is being built
    // -----------------------------------------------------------------------

    fn show_building(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_rect_before_wrap();
        let half_h = (avail.height() / 2.0).max(1.0);
        let side_w = (avail.width() * 0.18).clamp(160.0, 240.0);
        let col_w = ((avail.width() - side_w) / 2.0).max(1.0);

        let axial_rect = Rect::from_min_size(avail.min, Vec2::new(col_w, half_h));
        let coronal_rect = Rect::from_min_size(
            avail.min + Vec2::new(col_w, 0.0),
            Vec2::new(col_w, half_h),
        );
        let sagittal_rect = Rect::from_min_size(
            avail.min + Vec2::new(0.0, half_h),
            Vec2::new(col_w, half_h),
        );
        let info_rect = Rect::from_min_size(
            avail.min + Vec2::new(col_w, half_h),
            Vec2::new(col_w, half_h),
        );
        let side_rect = Rect::from_min_size(
            avail.min + Vec2::new(col_w * 2.0, 0.0),
            Vec2::new(side_w, avail.height()),
        );

        ui.allocate_rect(avail, Sense::hover());

        // ── Axial: show the middle raw frame ──────────────────────────────────
        {
            let painter = ui.painter().with_clip_rect(axial_rect);
            painter.rect_filled(axial_rect, 0.0, Color32::BLACK);

            if self.placeholder_tex.is_none() && !self.frames.is_empty() {
                let mid = self.frames.len() / 2;
                let img = frame_to_color_image(&self.frames[mid], self.window_center, self.window_width);
                self.placeholder_tex = Some(
                    ui.ctx().load_texture("mpr_placeholder", img, self.slice_texture_options()),
                );
            }

            if let Some(tex) = &self.placeholder_tex {
                let tid      = tex.id();
                let tex_size = tex.size_vec2();
                let scale    = (axial_rect.width() / tex_size.x)
                    .min(axial_rect.height() / tex_size.y);
                let img_rect = Rect::from_center_size(
                    axial_rect.center(),
                    tex_size * scale,
                );
                painter.image(
                    tid,
                    img_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }

            painter.text(
                axial_rect.min + Vec2::new(5.0, 3.0),
                Align2::LEFT_TOP,
                "Axial",
                FontId::proportional(11.0),
                Color32::from_rgb(255, 220, 0),
            );
            painter.rect_stroke(axial_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);
        }

        // ── Coronal + Sagittal: progress while building ───────────────────────
        for (rect, label) in [(coronal_rect, "Coronal"), (sagittal_rect, "Sagittal")] {
            let painter = ui.painter().with_clip_rect(rect);
            painter.rect_filled(rect, 0.0, Color32::BLACK);
            painter.text(
                rect.min + Vec2::new(5.0, 3.0),
                Align2::LEFT_TOP,
                label,
                FontId::proportional(11.0),
                Color32::from_rgb(255, 220, 0),
            );
            painter.rect_stroke(rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);

            let bar_w  = (rect.width() * 0.6).max(120.0);
            let bar_h  = 20.0_f32;
            let bar_rect = Rect::from_center_size(rect.center(), Vec2::new(bar_w, bar_h));

            match self.build_progress {
                Some((done, total)) if total > 0 => {
                    let fraction = done as f32 / total as f32;
                    let label_text = format!("Building volume… {done} / {total}");
                    ui.put(bar_rect, egui::ProgressBar::new(fraction).text(label_text));
                }
                _ => {
                    let spinner_center = rect.center() - Vec2::new(0.0, 16.0);
                    ui.put(
                        Rect::from_center_size(spinner_center, Vec2::splat(32.0)),
                        egui::Spinner::new().size(32.0),
                    );
                    painter.text(
                        rect.center() + Vec2::new(0.0, 8.0),
                        Align2::CENTER_TOP,
                        "Building volume…",
                        FontId::proportional(12.0),
                        Color32::GRAY,
                    );
                }
            }
        }

        // ── Info pane ─────────────────────────────────────────────────────────
        {
            let painter = ui.painter().with_clip_rect(info_rect);
            painter.rect_filled(info_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(info_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);
        }

        {
            let painter = ui.painter().with_clip_rect(side_rect);
            painter.rect_filled(side_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(side_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);
        }

        ui.ctx().request_repaint();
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

        // ── Loading placeholders ──────────────────────────────────────────────
        if self.volume.is_none() {
            if self.building || !self.frames.is_empty() {
                self.show_building(ui);
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("No frames loaded yet…")
                            .italics()
                            .color(Color32::GRAY),
                    );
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
            let ctx    = ui.ctx().clone();
            let cursor = self.cursor;
            let wc     = self.window_center;
            let ww     = self.window_width;

            let vol_arc = self.volume.as_ref().map(Arc::clone);

            let primary_iop: [f32; 6] = self.iop_or_identity();
            let overlay_snapshot: Option<RegOverlayParams> = {
                match (&self.reg_secondary, self.reg_secondary_iop, self.reg_matrix_inv) {
                    (Some(sec), Some(sec_iop), Some(matrix_inv)) => Some(RegOverlayParams {
                        secondary_vol:  Arc::clone(sec),
                        secondary_iop:  sec_iop,
                        matrix_inv,
                        secondary_wc:   self.reg_secondary_wc,
                        secondary_ww:   self.reg_secondary_ww,
                        blend:          self.reg_blend,
                        show_primary:   self.reg_show_primary,
                        show_secondary: self.reg_show_secondary,
                    }),
                    _ => None,
                }
            };
            let overlay_arc: Arc<Option<RegOverlayParams>> = Arc::new(overlay_snapshot);

            // Dose-wash: snapshot the first visible overlay (if any).
            // Arc::clone is cheap — no voxel data copied per frame.
            let dose_snapshot: Option<DoseOverlayParams> = self.overlays.iter()
                .find(|o| o.visible)
                .map(|o| DoseOverlayParams {
                    volume:        Arc::clone(&o.volume),
                    iop:           o.iop,
                    alpha:         o.alpha,
                    display_range: o.display_range,
                    colormap:      o.colormap,
                    dose_stops:    Arc::new(o.dose_stops.clone()),
                });
            let dose_arc: Arc<Option<DoseOverlayParams>> = Arc::new(dose_snapshot);
            let zoom = self.zoom;

            let mut any_pending = false;
            let slice_tex_opts = self.slice_texture_options();
            for (i, vp) in self.viewports.iter_mut().enumerate() {
                // 1. Poll: has a background task finished?
                if let Some(rx) = &vp.pending {
                    if let Ok(img) = rx.try_recv() {
                        vp.tex     = Some(ctx.load_texture(NAMES[i], img, slice_tex_opts));
                        vp.pending = None;
                    }
                }

                // 2. Schedule: if dirty and no task is running, launch one.
                if vp.dirty && vp.pending.is_none() {
                    if let Some(vol) = vol_arc.as_ref().map(Arc::clone) {
                        let (tx, rx)   = mpsc::channel();
                        vp.pending     = Some(rx);
                        vp.dirty       = false;
                        let plane      = vp.plane;
                        let ctx2       = ctx.clone();
                        let ov_arc     = Arc::clone(&overlay_arc);
                        let dose_arc   = Arc::clone(&dose_arc);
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
                            );
                            let _ = tx.send(img);
                            ctx2.request_repaint();
                        });
                    }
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
                    egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.ctrl => {
                        Some(delta.y)
                    }
                    _ => None,
                })
                .sum()
        });
        if ctrl_scroll != 0.0 {
            self.zoom = (self.zoom * (1.0 + ctrl_scroll * 0.1)).clamp(0.05, 20.0);
        }

        // ── Per-viewport render + input ───────────────────────────────────────
        let mut dirty = PaneDirtyFlags::default();
        let mut next_hover: Option<usize> = None;
        let mut cursor_in_any_viewport = false;

        const LABELS: [&str; 3] = ["Axial", "Coronal", "Sagittal"];

        // The viewport render+input loop is skipped while the info pane is
        // maximized — the axial / coronal / sagittal quadrants are hidden in
        // that mode, and skipping avoids painting them under the maximized
        // info content.
        for vp_idx in 0..3usize {
            if !vp_visible[vp_idx] {
                continue;
            }
            let rect  = vp_rects[vp_idx];
            let plane = self.viewports[vp_idx].plane;
            let tex_id = self.viewports[vp_idx].tex.as_ref().map(|t| t.id());
            let mut plane_transform: Option<(f32, f32, f32, bool, Pos2)> = None;

            // ── Render ───────────────────────────────────────────────────────
            let painter = ui.painter().with_clip_rect(rect);
            painter.rect_filled(rect, 0.0, Color32::BLACK);

            if let (Some(tid), Some((nz, ny, nx))) = (tex_id, vol_dims) {
                let (phys_w, phys_h) = plane_phys_size(plane, nz, ny, nx, spacing);
                if phys_w > 0.0 && phys_h > 0.0 {
                    let scale              = fit_scale_phys(phys_w, phys_h, rect) * self.zoom;
                    let (pu_mm, pv_mm_raw) = in_plane_cursor_mm(self.cursor, plane, spacing);
                    let v_flip = matches!(plane, Plane::Coronal | Plane::Sagittal);
                    let pv_mm  = if v_flip { phys_h - pv_mm_raw } else { pv_mm_raw };
                    let origin = rect.center() - Vec2::new(pu_mm * scale, pv_mm * scale);
                    plane_transform = Some((phys_w, phys_h, scale, v_flip, origin));
                    let img_rect = Rect::from_min_size(
                        origin,
                        Vec2::new(phys_w * scale, phys_h * scale),
                    );
                    let uv_rect = if v_flip {
                        Rect::from_min_max(Pos2::new(0.0, 1.0), Pos2::new(1.0, 0.0))
                    } else {
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))
                    };
                    painter.image(tid, img_rect, uv_rect, Color32::WHITE);
                }
            }

            // RT structures (contours) projected onto the current plane.
            if let Some((_, phys_h, scale, v_flip, origin)) = plane_transform {
                let hover_result = draw_structure_overlays(
                    &painter,
                    &self.structures,
                    self.structure_masks.as_ref(),
                    plane,
                    self.cursor,
                    vol_dims.unwrap_or((0, 0, 0)),
                    spacing,
                    self.iop(),
                    origin,
                    scale,
                    v_flip,
                    phys_h,
                    self.contour_display,
                    self.show_contour_vertices,
                    self.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]),
                    self.hovered_structure,
                    &self.structure_volume_mm3,
                );
                if let Some(d) = hover_result {
                    next_hover = d;
                    cursor_in_any_viewport = true;
                }
            }

            // Crosshair — always at viewport centre.  The arms stop short of
            // each edge to leave room for the anatomical-orientation labels
            // (R / L / A / P / S / I) drawn below.
            let center     = rect.center();
            let ch_stroke  = Stroke::new(1.0, Color32::from_rgb(255, 220, 0));
            let gap        = 8.0_f32;
            let edge_inset = 22.0_f32;
            painter.line_segment(
                [Pos2::new(rect.min.x + edge_inset, center.y), Pos2::new(center.x - gap, center.y)],
                ch_stroke,
            );
            painter.line_segment(
                [Pos2::new(center.x + gap, center.y), Pos2::new(rect.max.x - edge_inset, center.y)],
                ch_stroke,
            );
            painter.line_segment(
                [Pos2::new(center.x, rect.min.y + edge_inset), Pos2::new(center.x, center.y - gap)],
                ch_stroke,
            );
            painter.line_segment(
                [Pos2::new(center.x, center.y + gap), Pos2::new(center.x, rect.max.y - edge_inset)],
                ch_stroke,
            );

            // Viewport label.
            painter.text(
                rect.min + Vec2::new(5.0, 3.0),
                Align2::LEFT_TOP,
                LABELS[vp_idx],
                FontId::proportional(11.0),
                Color32::from_rgb(255, 220, 0),
            );

            // Patient-orientation labels (R/L/A/P/S/I) on each edge, derived
            // from the DICOM ImageOrientationPatient so the markers stay
            // correct for non-standard scan orientations.
            if let Some(iop) = self.iop() {
                let labels = orientation_labels_for_plane(plane, iop);
                let orient_font = FontId::proportional(13.0);
                let orient_color = Color32::from_rgb(255, 220, 0);
                let center = rect.center();
                const EDGE_PAD: f32 = 4.0;
                painter.text(
                    Pos2::new(center.x, rect.min.y + EDGE_PAD),
                    Align2::CENTER_TOP,
                    labels[0],
                    orient_font.clone(),
                    orient_color,
                );
                painter.text(
                    Pos2::new(center.x, rect.max.y - EDGE_PAD),
                    Align2::CENTER_BOTTOM,
                    labels[1],
                    orient_font.clone(),
                    orient_color,
                );
                painter.text(
                    Pos2::new(rect.min.x + EDGE_PAD, center.y),
                    Align2::LEFT_CENTER,
                    labels[2],
                    orient_font.clone(),
                    orient_color,
                );
                painter.text(
                    Pos2::new(rect.max.x - EDGE_PAD, center.y),
                    Align2::RIGHT_CENTER,
                    labels[3],
                    orient_font,
                    orient_color,
                );
            }

            // Border.
            painter.rect_stroke(rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);

            // ── Input: scroll (slice navigation — skip when Ctrl is held) ───────
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if ui.rect_contains_pointer(rect) && scroll != 0.0
                && !ui.input(|i| i.modifiers.ctrl)
            {
                let step = if scroll > 0.0 { -1.0_f32 } else { 1.0_f32 };
                if let Some((nz, ny, nx)) = vol_dims {
                    match plane {
                        Plane::Axial => {
                            self.cursor.z = (self.cursor.z + step)
                                .clamp(0.0, nz.saturating_sub(1) as f32);
                            dirty.axial = true;
                        }
                        Plane::Coronal => {
                            self.cursor.y = (self.cursor.y + step)
                                .clamp(0.0, ny.saturating_sub(1) as f32);
                            dirty.coronal = true;
                        }
                        Plane::Sagittal => {
                            self.cursor.x = (self.cursor.x + step)
                                .clamp(0.0, nx.saturating_sub(1) as f32);
                            dirty.sagittal = true;
                        }
                    }
                }
            }

            // ── Marker dots ──────────────────────────────────────────────────
            if let Some((_, phys_h, scale, v_flip, origin)) = plane_transform {
                let (dz, dy, dx) = spacing;
                for marker in &self.markers {
                    let (mu_mm, mv_mm_raw, on_slice) = match plane {
                        Plane::Axial => (
                            marker.x_mm, marker.y_mm,
                            (marker.z_mm / dz).round() as usize == self.cursor.axial_index(),
                        ),
                        Plane::Coronal => (
                            marker.x_mm, marker.z_mm,
                            (marker.y_mm / dy).round() as usize == self.cursor.coronal_index(),
                        ),
                        Plane::Sagittal => (
                            marker.y_mm, marker.z_mm,
                            (marker.x_mm / dx).round() as usize == self.cursor.sagittal_index(),
                        ),
                    };
                    let mv_mm = if v_flip { phys_h - mv_mm_raw } else { mv_mm_raw };
                    if on_slice {
                        let sx = origin.x + mu_mm * scale;
                        let sy = origin.y + mv_mm * scale;
                        match &marker.kind {
                            MarkerKind::Isocenter(_) => {
                                let arm = 5.0_f32;
                                let color = Color32::from_rgb(255, 220, 0);
                                painter.line_segment(
                                    [Pos2::new(sx - arm, sy - arm), Pos2::new(sx + arm, sy + arm)],
                                    Stroke::new(1.5, color),
                                );
                                painter.line_segment(
                                    [Pos2::new(sx + arm, sy - arm), Pos2::new(sx - arm, sy + arm)],
                                    Stroke::new(1.5, color),
                                );
                            }
                            MarkerKind::UserDefined => {
                                painter.circle_stroke(
                                    Pos2::new(sx, sy),
                                    5.0,
                                    Stroke::new(1.5, Color32::from_rgb(255, 80, 80)),
                                );
                            }
                        }
                    }
                }
            }

            // ── Input: drag ───────────────────────────────────────────────────
            let response = ui.interact(rect, ui.id().with(vp_idx), Sense::click_and_drag());

            // Maximize/restore button — added AFTER ui.interact so the button
            // is the topmost interactive widget at its rect and receives the
            // click. (egui hit-tests in reverse registration order; if the
            // button were added first, the viewport-wide interact would
            // swallow the click.)
            let this_quadrant = match plane {
                Plane::Axial => MaximizedQuadrant::Axial,
                Plane::Coronal => MaximizedQuadrant::Coronal,
                Plane::Sagittal => MaximizedQuadrant::Sagittal,
            };
            if let Some(new_state) = render_viewport_maximize_button(
                ui,
                rect,
                this_quadrant,
                self.maximized_quadrant,
            ) {
                self.maximized_quadrant = new_state;
            }

            // ── Left-drag: pan / navigate ─────────────────────────────────────
            if response.dragged_by(egui::PointerButton::Primary) {
                let delta = response.drag_delta();
                if let Some((nz, ny, nx)) = vol_dims {
                    let (dz, dy, dx) = spacing;
                    let (phys_w, phys_h) = plane_phys_size(plane, nz, ny, nx, spacing);
                    let scale = fit_scale_phys(phys_w, phys_h, rect) * self.zoom;
                    if scale > 0.0 {
                        match plane {
                            Plane::Axial => {
                                self.cursor.x = (self.cursor.x - delta.x / (dx * scale))
                                    .clamp(0.0, nx.saturating_sub(1) as f32);
                                self.cursor.y = (self.cursor.y - delta.y / (dy * scale))
                                    .clamp(0.0, ny.saturating_sub(1) as f32);
                                dirty.sagittal = true;
                                dirty.coronal  = true;
                            }
                            Plane::Coronal => {
                                self.cursor.x = (self.cursor.x - delta.x / (dx * scale))
                                    .clamp(0.0, nx.saturating_sub(1) as f32);
                                self.cursor.z = (self.cursor.z + delta.y / (dz * scale))
                                    .clamp(0.0, nz.saturating_sub(1) as f32);
                                dirty.sagittal = true;
                                dirty.axial    = true;
                            }
                            Plane::Sagittal => {
                                self.cursor.y = (self.cursor.y - delta.x / (dy * scale))
                                    .clamp(0.0, ny.saturating_sub(1) as f32);
                                self.cursor.z = (self.cursor.z + delta.y / (dz * scale))
                                    .clamp(0.0, nz.saturating_sub(1) as f32);
                                dirty.coronal = true;
                                dirty.axial   = true;
                            }
                        }
                    }
                }
            }

            // ── Right-drag: windowing ─────────────────────────────────────────
            if response.dragged_by(egui::PointerButton::Secondary) {
                let delta = response.drag_delta();
                self.window_width  = (self.window_width  + delta.x as f64 * 2.0).max(1.0);
                self.window_center -= delta.y as f64 * 2.0;
                dirty.mark_all();
                self.invalidate_bev();
            }

            // ── Double-click: place point marker ─────────────────────────────
            if response.double_clicked() {
                if let (Some(pos), Some((nz, ny, nx))) =
                    (response.interact_pointer_pos(), vol_dims)
                {
                    let (dz, dy, dx) = spacing;
                    if dx > 0.0 && dy > 0.0 && dz > 0.0 {
                        if let Some((_, phys_h, scale, v_flip, origin)) = plane_transform {
                            let u_mm = (pos.x - origin.x) / scale;
                            let v_mm_raw = (pos.y - origin.y) / scale;
                            let v_mm = if v_flip { phys_h - v_mm_raw } else { v_mm_raw };
                            let (xi, yi, zi) = match plane {
                                Plane::Axial => (
                                    (u_mm / dx).round().clamp(0.0, (nx - 1) as f32) as usize,
                                    (v_mm / dy).round().clamp(0.0, (ny - 1) as f32) as usize,
                                    self.cursor.axial_index(),
                                ),
                                Plane::Coronal => (
                                    (u_mm / dx).round().clamp(0.0, (nx - 1) as f32) as usize,
                                    self.cursor.coronal_index(),
                                    (v_mm / dz).round().clamp(0.0, (nz - 1) as f32) as usize,
                                ),
                                Plane::Sagittal => (
                                    self.cursor.sagittal_index(),
                                    (u_mm / dy).round().clamp(0.0, (ny - 1) as f32) as usize,
                                    (v_mm / dz).round().clamp(0.0, (nz - 1) as f32) as usize,
                                ),
                            };
                            let hu = self.volume.as_ref().map(|v| v.data[[zi, yi, xi]]);
                            if let Some(hu) = hu {
                                // Sample dose at the same patient position, if an overlay is present.
                                let dose_gy = self.overlays.iter().find(|o| o.visible).and_then(|ov| {
                                    let vol = self.volume.as_ref()?;
                                    let p_iop = self.iop_or_identity();
                                    let col_dir = [p_iop[0], p_iop[1], p_iop[2]];
                                    let row_dir = [p_iop[3], p_iop[4], p_iop[5]];
                                    let normal  = geometry::cross3(col_dir, row_dir);
                                    let (pdz, pdy, pdx) = vol.spacing;
                                    let orig = vol.origin;
                                    let px = orig[0] + xi as f32 * pdx * col_dir[0] + yi as f32 * pdy * row_dir[0] + zi as f32 * pdz * normal[0];
                                    let py = orig[1] + xi as f32 * pdx * col_dir[1] + yi as f32 * pdy * row_dir[1] + zi as f32 * pdz * normal[1];
                                    let pz = orig[2] + xi as f32 * pdx * col_dir[2] + yi as f32 * pdy * row_dir[2] + zi as f32 * pdz * normal[2];
                                    let d_iop = ov.iop;
                                    let d_col = [d_iop[0], d_iop[1], d_iop[2]];
                                    let d_row = [d_iop[3], d_iop[4], d_iop[5]];
                                    let d_nrm = geometry::cross3(d_col, d_row);
                                    let (d_dz, d_dy, d_dx) = ov.volume.spacing;
                                    let d_orig = ov.volume.origin;
                                    let off = [px - d_orig[0], py - d_orig[1], pz - d_orig[2]];
                                    let dc  = geometry::dot3(off, d_col) / d_dx;
                                    let dr  = geometry::dot3(off, d_row) / d_dy;
                                    let dz_f = geometry::dot3(off, d_nrm) / d_dz;
                                    let nz = ov.volume.n_slices() as f32;
                                    let nr = ov.volume.rows()    as f32;
                                    let nc = ov.volume.cols()    as f32;
                                    if dz_f < 0.0 || dz_f >= nz || dr < 0.0 || dr >= nr || dc < 0.0 || dc >= nc {
                                        return None;
                                    }
                                    Some(slice_extraction::dose_sample_trilinear(&ov.volume, dz_f, dr, dc))
                                });
                                self.markers.push(PointMarker {
                                    x_mm: xi as f32 * dx,
                                    y_mm: yi as f32 * dy,
                                    z_mm: zi as f32 * dz,
                                    hu,
                                    dose_gy,
                                    kind: MarkerKind::UserDefined,
                                });
                            }
                        }
                    }
                }
            }
        }

        // Update cross-viewport hover state. When the cursor isn't over any
        // viewport at all, clear the highlight; otherwise adopt whatever the
        // hovering viewport reported (None or Some(idx)).
        self.hovered_structure = if cursor_in_any_viewport { next_hover } else { None };

        // ── Info content pane (bottom-middle, or full area if maximized) ────
        if info_visible {
            let painter = ui.painter().with_clip_rect(info_content_rect);
            painter.rect_filled(info_content_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(info_content_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);

            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(info_content_rect.shrink(8.0)));
            show_info_content(self, &mut child, vol_dims, spacing, &mut dirty);
        }

        // ── Right-side patient/tabs pane ────────────────────────────────────
        {
            let painter = ui.painter().with_clip_rect(info_side_rect);
            painter.rect_filled(info_side_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(info_side_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);

            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(info_side_rect.shrink(8.0)));
            show_info_sidebar(self, &mut child, vol_dims, spacing, &mut dirty);
        }

        // ── Propagate dirty flags ─────────────────────────────────────────────
        if dirty.axial    { self.viewports[0].invalidate(); }
        if dirty.coronal  { self.viewports[1].invalidate(); }
        if dirty.sagittal { self.viewports[2].invalidate(); }

        // ── App-level fullscreen toggle (lower-right of the whole viewer) ─────
        // Added last so it sits on top of everything else in the hit-test order.
        {
            const BTN_SIZE: f32 = 22.0;
            const BTN_PAD:  f32 = 6.0;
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
                RichText::new(label).size(14.0).color(Color32::from_rgb(240, 240, 240)),
            )
            .fill(Color32::from_rgb(36, 36, 36))
            .stroke(Stroke::new(1.0, Color32::from_gray(96)));
            if ui.put(btn_rect, button).on_hover_text(tooltip).clicked() {
                self.app_fullscreen = !self.app_fullscreen;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Structure cache management
    // -----------------------------------------------------------------------

    fn poll_structure_cache_build(&mut self, ctx: &egui::Context) {
        let mut completed = false;

        if let Some(rx) = &self.structure_masks_pending {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    StructureBuildMsg::Progress { generation, done, total }
                        if generation == self.structure_build_generation =>
                    {
                        self.structure_build_progress = Some((done, total));
                    }
                    StructureBuildMsg::RoiReady { generation, index, mesh }
                        if generation == self.structure_build_generation =>
                    {
                        if self.structure_volume_mm3.len() <= index {
                            self.structure_volume_mm3.resize(index + 1, None);
                        }
                        if let Some(global_cache) = self.structure_masks.as_mut() {
                            self.structure_volume_mm3[index] = Some(mesh.voxel_mm3);
                            if index < global_cache.per_structure.len() {
                                global_cache.per_structure[index] = Some(mesh);
                            }
                        }
                        if self.structure_auto_activate_pending.get(index).copied().unwrap_or(false)
                            && !self.structure_visibility_touched.get(index).copied().unwrap_or(false)
                        {
                            if let Some(roi) = self.structures.get_mut(index) {
                                roi.visible = true;
                            }
                            if let Some(flag) = self.structure_auto_activate_pending.get_mut(index) {
                                *flag = false;
                            }
                        }
                    }
                    StructureBuildMsg::Done { generation }
                        if generation == self.structure_build_generation =>
                    {
                        completed = true;
                        break;
                    }
                    _ => {}
                }
            }
            ctx.request_repaint();
        }

        if completed {
            self.structure_masks_pending = None;
            self.structure_build_progress = None;
            self.structure_masks_dirty = false;
        }
    }

    fn ensure_structure_masks(
        &mut self,
        dims: (usize, usize, usize),
        spacing: (f32, f32, f32),
        ctx: &egui::Context,
    ) {
        if !self.structure_masks_dirty {
            if let Some(cache) = self.structure_masks.as_ref() {
                if cache.dims == dims && cache.spacing == spacing {
                    return;
                }
            }
        }

        if self.structure_masks_pending.is_some() {
            return;
        }

        if self.structures.is_empty() {
            self.structure_masks = Some(StructureMaskCache {
                dims,
                spacing,
                per_structure: Vec::new(),
            });
            self.structure_masks_dirty = false;
            self.structure_build_progress = None;
            return;
        }

        if self.structure_visibility_touched.len() != self.structures.len() {
            self.structure_visibility_touched = vec![false; self.structures.len()];
        }
        if self.structure_deferred_large.len() != self.structures.len() {
            self.structure_deferred_large = vec![false; self.structures.len()];
        }
        if self.structure_auto_activate_pending.len() != self.structures.len() {
            self.structure_auto_activate_pending = vec![false; self.structures.len()];
        }
        if self.structure_volume_mm3.len() != self.structures.len() {
            self.structure_volume_mm3 = vec![None; self.structures.len()];
        }
        if self.structure_dvh_selected.len() != self.structures.len() {
            self.structure_dvh_selected = vec![false; self.structures.len()];
        }

        if let Some(cache) = self.structure_masks.as_ref() {
            if cache.dims != dims || cache.spacing != spacing {
                self.structure_masks = None;
                self.structure_volume_mm3 = vec![None; self.structures.len()];
            }
        }

        if self.structure_masks.is_none() {
            self.structure_masks = Some(StructureMaskCache {
                dims,
                spacing,
                per_structure: vec![None; self.structures.len()],
            });
        }

        let mut auto_changed = false;
        for i in 0..self.structures.len() {
            let est = estimate_structure_voxel_volume(&self.structures[i], spacing);
            let is_large = est > DEFER_LARGE_ROI_VOXEL_THRESHOLD;
            if self.structure_deferred_large[i] != is_large {
                self.structure_deferred_large[i] = is_large;
            }
            if is_large
                && !self.structure_visibility_touched[i]
                && self.structures[i].visible
            {
                self.structures[i].visible = false;
                auto_changed = true;
            }
        }
        if auto_changed {
            self.structure_masks_dirty = true;
        }

        // One-time default: mirror the post-deferral visibility into the DVH
        // selection so freshly-loaded ROIs that are drawn on the MPR are also
        // pre-ticked in the DVH plot. Subsequent passes keep the user's
        // choices.
        if !self.structure_dvh_selection_initialized {
            for i in 0..self.structures.len() {
                if let Some(sel) = self.structure_dvh_selected.get_mut(i) {
                    *sel = self.structures[i].visible;
                }
            }
            self.structure_dvh_selection_initialized = true;
        }

        let has_any_cached = self
            .structure_masks
            .as_ref()
            .map(|c| c.per_structure.iter().any(|e| e.is_some()))
            .unwrap_or(false);

        if !has_any_cached {
            for i in 0..self.structures.len() {
                if self.structure_deferred_large[i] && !self.structure_visibility_touched[i] {
                    self.structure_auto_activate_pending[i] = false;
                    continue;
                }
                if !self.structure_visibility_touched[i] {
                    self.structure_auto_activate_pending[i] = true;
                    if self.structures[i].visible {
                        self.structures[i].visible = false;
                    }
                }
            }
        }

        let generation = self.structure_build_generation;
        let missing_flags: Vec<bool> = self
            .structure_masks
            .as_ref()
            .map(|c| c.per_structure.iter().map(|e| e.is_none()).collect())
            .unwrap_or_else(|| vec![true; self.structures.len()]);
        let build_flags: Vec<bool> = (0..self.structures.len())
            .map(|i| {
                let requested = self.structure_auto_activate_pending.get(i).copied().unwrap_or(false)
                    || self.structures.get(i).map(|s| s.visible).unwrap_or(false);
                requested && missing_flags.get(i).copied().unwrap_or(true)
            })
            .collect();
        let total = build_flags.iter().filter(|&&b| b).count();
        if total == 0 {
            self.structure_masks_dirty = false;
            self.structure_build_progress = None;
            return;
        }
        let (tx, rx) = mpsc::channel::<StructureBuildMsg>();
        let structures = self.structures.clone();
        self.structure_masks_pending = Some(rx);
        self.structure_build_progress = Some((0, total));
        self.structure_masks_dirty = false;
        ctx.request_repaint();

        std::thread::spawn(move || {
            build_structure_slice_cache_with_progress(
                &structures,
                &build_flags,
                dims,
                spacing,
                generation,
                &tx,
            );
            let _ = tx.send(StructureBuildMsg::Done { generation });
        });
    }
}

// ---------------------------------------------------------------------------
// Free helpers (pure functions, no self borrow)
// ---------------------------------------------------------------------------

/// Pick the anatomical label (R/L/A/P/S/I) for a unit-ish patient-LPS
/// direction vector by taking the axis with the largest absolute component.
fn anatomical_label_for_direction(dir: [f32; 3]) -> &'static str {
    let abs = [dir[0].abs(), dir[1].abs(), dir[2].abs()];
    let max_axis = if abs[0] >= abs[1] && abs[0] >= abs[2] {
        0
    } else if abs[1] >= abs[2] {
        1
    } else {
        2
    };
    let positive = dir[max_axis] >= 0.0;
    match max_axis {
        0 if positive => "L",     // +X = patient's Left (DICOM LPS)
        0 => "R",
        1 if positive => "P",     // +Y = Posterior
        1 => "A",
        _ if positive => "S",     // +Z = Superior
        _ => "I",
    }
}

/// Returns the anatomical labels for the four edges of an MPR viewport,
/// derived from the patient orientation in the DICOM dataset (IOP). Order is
/// `[top, bottom, left, right]`. The result already accounts for the v-flip
/// applied to coronal and sagittal viewports so the patient's superior is
/// always at screen-top in those views.
fn orientation_labels_for_plane(plane: Plane, iop: [f32; 6]) -> [&'static str; 4] {
    let col_dir = [iop[0], iop[1], iop[2]];        // image col axis (patient mm)
    let row_dir = [iop[3], iop[4], iop[5]];        // image row axis (patient mm)
    let slice_normal = geometry::cross3(col_dir, row_dir); // volume k axis

    let (right_dir, down_dir) = match plane {
        // Axial: horizontal = col, vertical-down = row (no v-flip).
        Plane::Axial => (col_dir, row_dir),
        // Coronal: horizontal = col, vertical-down = -slice_normal (v-flip is
        // applied so +slice_normal — typically patient superior — is at top).
        Plane::Coronal => (
            col_dir,
            [-slice_normal[0], -slice_normal[1], -slice_normal[2]],
        ),
        // Sagittal: horizontal = row, vertical-down = -slice_normal (same v-flip).
        Plane::Sagittal => (
            row_dir,
            [-slice_normal[0], -slice_normal[1], -slice_normal[2]],
        ),
    };
    let left_dir = [-right_dir[0], -right_dir[1], -right_dir[2]];
    let up_dir = [-down_dir[0], -down_dir[1], -down_dir[2]];

    [
        anatomical_label_for_direction(up_dir),
        anatomical_label_for_direction(down_dir),
        anatomical_label_for_direction(left_dir),
        anatomical_label_for_direction(right_dir),
    ]
}

/// Draw the small maximize/restore button at the top-right of `viewport_rect`
/// for the axial/coronal/sagittal MPR views. Returns the new value for
/// `MprViewer::maximized_quadrant` when the button is clicked, or `None` if
/// nothing changed.
fn render_viewport_maximize_button(
    ui: &mut egui::Ui,
    viewport_rect: Rect,
    this_quadrant: MaximizedQuadrant,
    current: Option<MaximizedQuadrant>,
) -> Option<Option<MaximizedQuadrant>> {
    const BTN_SIZE: f32 = 22.0;
    const BTN_PAD: f32 = 6.0;
    let btn_rect = Rect::from_min_size(
        Pos2::new(
            viewport_rect.max.x - BTN_SIZE - BTN_PAD,
            viewport_rect.min.y + BTN_PAD,
        ),
        Vec2::splat(BTN_SIZE),
    );
    let am_maximized = current == Some(this_quadrant);
    let (label, tooltip) = if am_maximized {
        ("⊟", "Restore the four-quadrant layout")
    } else {
        ("⛶", "Maximize this view to cover all four viewports")
    };
    let button = egui::Button::new(
        RichText::new(label).size(14.0).color(Color32::from_rgb(240, 240, 240)),
    )
    .fill(Color32::from_rgb(36, 36, 36))
    .stroke(Stroke::new(1.0, Color32::from_gray(96)));
    let response = ui.put(btn_rect, button);
    let clicked = response.clicked();
    let hovered = response.hovered();
    response.on_hover_text(tooltip);
    if clicked || hovered {
        log::debug!(
            "[layout] viewport button @ {:?}: hovered={hovered} clicked={clicked}",
            this_quadrant
        );
    }
    if clicked {
        Some(if am_maximized { None } else { Some(this_quadrant) })
    } else {
        None
    }
}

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
