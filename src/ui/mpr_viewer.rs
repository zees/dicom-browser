use egui::{
    Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};

use std::sync::{mpsc, Arc};
use std::sync::atomic::{AtomicUsize, Ordering};
use rayon::prelude::*;

use crate::volume::{
    frame_to_color_image, windowing::hu_slice_to_color_image, Cursor3D, ImageVolume,
    OverlayLayer, RawFrame, RtStructure, SamplingGeometry,
};

// ---------------------------------------------------------------------------
// Internal types
// ---------------------------------------------------------------------------

/// A point marker placed by the user via double-click.
///
/// Coordinates are in millimetres in voxel space.  The `hu` field holds the
/// Hounsfield value sampled at the voxel.  Additional per-point values (e.g.
/// dose in Gy) can be added here when the corresponding overlays are available.
#[derive(Clone)]
pub struct PointMarker {
    pub x_mm: f32,
    pub y_mm: f32,
    pub z_mm: f32,
    pub hu:   f32,
}

/// Which anatomical plane a viewport renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plane {
    /// XY plane — scroll changes Z.  Drag changes X + Y.
    Axial,
    /// XZ plane — scroll changes Y.  Drag changes X + Z.
    Coronal,
    /// YZ plane — scroll changes X.  Drag changes Y + Z.
    Sagittal,
}

struct ViewportState {
    plane:   Plane,
    tex:     Option<TextureHandle>,
    /// Set when a new slice image is needed.  Cleared once a background task
    /// is scheduled so we don't spawn duplicate tasks.
    dirty:   bool,
    /// Receives the `ColorImage` produced by the background extraction task.
    /// The stale `tex` is kept visible until the new image arrives.
    pending: Option<mpsc::Receiver<egui::ColorImage>>,
}

struct StructureMaskCache {
    dims: (usize, usize, usize), // (nz, ny, nx)
    spacing: (f32, f32, f32),    // (dz, dy, dx)
    per_structure: Vec<Option<StructureOccupancy>>,
}

#[derive(Clone)]
struct ResolvedContourSampling {
    contour_index: usize,
    points_mm: Vec<[f32; 3]>,
    geometry: SamplingGeometry,
    plane_offset_mm: f32,
}

#[derive(Clone, Copy)]
struct StructureNativeLattice {
    image_orientation: [f32; 6],
    image_position: [f32; 3],
    pixel_spacing: (f32, f32),
    slice_spacing: f32,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
struct TargetCacheLattice {
    dims: (usize, usize, usize),
    spacing: (f32, f32, f32),
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
struct NativeOccupancyShape {
    slice_start: i32,
    row_start: i32,
    col_start: i32,
    slices: usize,
    rows: usize,
    cols: usize,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
enum OccupancyLattice {
    Native(StructureNativeLattice, NativeOccupancyShape),
    Target(TargetCacheLattice),
}

#[derive(Clone)]
struct StructureOccupancy {
    lattice: OccupancyLattice,
    filled_cells: Vec<u8>,
    voxel_mm3: f32,
}

#[derive(Clone, Copy)]
struct ContourPlaneFrame {
    iop: [f32; 6],
    ipp: [f32; 3],
    row_dir: [f32; 3],
    col_dir: [f32; 3],
    normal: [f32; 3],
    ps_row: f32,
    ps_col: f32,
    contour_offset_mm: f32,
}

const DEFER_LARGE_ROI_VOXEL_THRESHOLD: usize = 2_000_000;

enum StructureBuildMsg {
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

impl ViewportState {
    fn new(plane: Plane) -> Self {
        Self { plane, tex: None, dirty: true, pending: None }
    }

    fn invalidate(&mut self) {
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
    fn reset(&mut self) {
        self.tex     = None;
        self.dirty   = true;
        self.pending = None;
    }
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

    /// Physical voxel spacing in mm `(dz, dy, dx)`, set from DICOM metadata
    /// before `sort_and_build()` is called so the volume is built with correct
    /// spacing from the start.
    pub spacing_mm: Option<(f32, f32, f32)>,

    /// ImageOrientationPatient direction cosines — used to derive the slice
    /// normal for spatial sorting.
    pub iop: Option<[f32; 6]>,

    /// Progress of the background volume build: `(slices_done, total_slices)`.
    pub build_progress: Option<(usize, usize)>,

    // ── Patient demographics (displayed in the info pane) ────────────────────
    pub patient_name: String,
    pub patient_id:   String,
    /// Raw DICOM date string (YYYYMMDD).
    pub birth_date:   String,
    pub sex:          String,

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
    /// Dose-wash / PET / secondary-volume overlays (not yet rendered).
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
}

impl MprViewer {
    pub fn new(window_center: f64, window_width: f64) -> Self {
        Self {
            frames:      Vec::new(),
            frame_order: Vec::new(),
            volume:      None,
            cursor:      Cursor3D::new(0.0, 0.0, 0.0),
            window_center,
            window_width,
            error:       None,
            viewports: [
                ViewportState::new(Plane::Axial),
                ViewportState::new(Plane::Coronal),
                ViewportState::new(Plane::Sagittal),
            ],
            spacing_mm:      None,
            iop:             None,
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
            markers:     Vec::new(),
            patient_name: String::new(),
            patient_id:   String::new(),
            birth_date:   String::new(),
            sex:          String::new(),
            reg_secondary:      None,
            reg_secondary_iop:  None,
            reg_matrix_fwd:     None,
            reg_matrix_inv:     None,
            reg_blend:          0.5,
            reg_show_primary:   true,
            reg_show_secondary: true,
            reg_secondary_wc:   128.0,
            reg_secondary_ww:   256.0,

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
    pub fn prepare_for_build(&mut self) -> (Vec<RawFrame>, Vec<(usize, usize)>, Option<(f32, f32, f32)>, Option<[f32; 6]>) {
        self.building = true;
        (
            std::mem::take(&mut self.frames),
            std::mem::take(&mut self.frame_order),
            self.spacing_mm,
            self.iop,
        )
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
        self.volume = Some(Arc::new(volume));
        self.invalidate_structure_cache();
        for vp in &mut self.viewports {
            vp.reset();
        }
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
            eprintln!(
                "RTSTRUCT DBG: ROI[{i}] '{}' contours={} z_range_mm=[{z_min:.3},{z_max:.3}] source_iop={:?} source_dz={:?}",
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
        self.invalidate_structure_cache();
    }

    fn invalidate_structure_cache(&mut self) {
        self.structure_masks = None;
        self.request_structure_cache_rebuild();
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
        let avail  = ui.available_rect_before_wrap();
        let half_w = (avail.width()  / 2.0).max(1.0);
        let half_h = (avail.height() / 2.0).max(1.0);

        let axial_rect    = Rect::from_min_size(avail.min,                             Vec2::new(half_w, half_h)); // top-left
        let coronal_rect  = Rect::from_min_size(avail.min + Vec2::new(half_w, 0.0),    Vec2::new(half_w, half_h)); // top-right
        let sagittal_rect = Rect::from_min_size(avail.min + Vec2::new(0.0,    half_h), Vec2::new(half_w, half_h)); // bottom-left
        let info_rect     = Rect::from_min_size(avail.min + Vec2::new(half_w, half_h), Vec2::new(half_w, half_h)); // bottom-right

        ui.allocate_rect(avail, Sense::hover());

        // ── Axial: show the middle raw frame ──────────────────────────────────
        {
            let painter = ui.painter().with_clip_rect(axial_rect);
            painter.rect_filled(axial_rect, 0.0, Color32::BLACK);

            if self.placeholder_tex.is_none() && !self.frames.is_empty() {
                let mid = self.frames.len() / 2;
                let img = frame_to_color_image(&self.frames[mid], self.window_center, self.window_width);
                self.placeholder_tex = Some(
                    ui.ctx().load_texture("mpr_placeholder", img, TextureOptions::default()),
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
                    // Total not yet known — show indeterminate spinner.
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
                // Background thread is building (frames drained) OR frames are
                // still streaming in — show the partial layout with spinners.
                self.show_building(ui);
            } else {
                // Truly empty: no frames received yet.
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
        //   ┌──────────────┬──────────────┐
        //   │   Axial      │   Coronal    │
        //   │   [0]        │   [1]        │
        //   ├──────────────┼──────────────┤
        //   │   Sagittal   │   Info       │
        //   │   [2]        │              │
        //   └──────────────┴──────────────┘
        //
        let avail  = ui.available_rect_before_wrap();
        let half_w = (avail.width()  / 2.0).max(1.0);
        let half_h = (avail.height() / 2.0).max(1.0);

        // vp_rects[i] corresponds to viewports[i].
        let vp_rects = [
            Rect::from_min_size(avail.min,                                    Vec2::new(half_w, half_h)), // [0] Axial    top-left
            Rect::from_min_size(avail.min + Vec2::new(half_w, 0.0),           Vec2::new(half_w, half_h)), // [1] Coronal  top-right
            Rect::from_min_size(avail.min + Vec2::new(0.0,    half_h),        Vec2::new(half_w, half_h)), // [2] Sagittal bottom-left
        ];
        let info_rect = Rect::from_min_size(
            avail.min + Vec2::new(half_w, half_h),
            Vec2::new(half_w, half_h),
        );

        // Claim the full available area so egui's layout cursor advances past us.
        ui.allocate_rect(avail, Sense::hover());

        // ── Async texture refresh ─────────────────────────────────────────────
        //
        // Slice extraction (especially coronal/sagittal) is memory-bound and
        // can take tens of milliseconds on a large volume.  To avoid blocking
        // the UI thread we run each extraction on rayon's thread pool and keep
        // displaying the previous (stale) texture until the new one arrives.
        {
            const NAMES: [&str; 3] = ["mpr_axial", "mpr_coronal", "mpr_sagittal"];
            let ctx    = ui.ctx().clone();
            let cursor = self.cursor;
            let wc     = self.window_center;
            let ww     = self.window_width;

            // Clone the Arc once — cheap, zero-copy.
            let vol_arc = self.volume.as_ref().map(Arc::clone);

            // Snapshot overlay params for the rayon closures (must be Send).
            let primary_iop: [f32; 6] = self.iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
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
            // Wrap in Arc so each viewport closure can clone cheaply.
            let overlay_arc: Arc<Option<RegOverlayParams>> = Arc::new(overlay_snapshot);

            let mut any_pending = false;
            for (i, vp) in self.viewports.iter_mut().enumerate() {
                // 1. Poll: has a background task finished?
                if let Some(rx) = &vp.pending {
                    if let Ok(img) = rx.try_recv() {
                        vp.tex     = Some(ctx.load_texture(NAMES[i], img, TextureOptions::default()));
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
                        rayon::spawn(move || {
                            let img = extract_slice_image(
                                &vol,
                                primary_iop,
                                cursor,
                                plane,
                                wc,
                                ww,
                                ov_arc.as_ref().as_ref(),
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

            // Keep repainting while background tasks are in flight so textures
            // are swapped in as soon as they arrive.
            if any_pending {
                ctx.request_repaint();
            }
        }

        // ── Snapshot of volume dimensions + spacing (avoids re-borrowing) ─────
        let vol_dims: Option<(usize, usize, usize)> = self
            .volume
            .as_ref()
            .map(|v| (v.n_slices(), v.rows(), v.cols()));

        // Physical mm spacing: (dz, dy, dx).  Falls back to 1 mm isotropic so
        // the viewer is still usable when metadata is absent.
        let spacing: (f32, f32, f32) = self
            .volume
            .as_ref()
            .map(|v| v.spacing)
            .unwrap_or((1.0, 1.0, 1.0));

        if let Some((nz, ny, nx)) = vol_dims {
            self.ensure_structure_masks((nz, ny, nx), spacing, ui.ctx());
        }

        // ── Ctrl + scroll → zoom all viewports ───────────────────────────────
        // Disable egui's built-in Ctrl+scroll zoom so we can handle it here;
        // otherwise egui consumes the event and smooth_scroll_delta stays zero.
        ui.ctx().options_mut(|o| o.zoom_with_keyboard = false);

        // Read directly from the raw event queue — more reliable than
        // smooth_scroll_delta which may not receive Ctrl+scroll events.
        let ctrl_scroll: f32 = ui.input(|i| {
            if !avail.contains(i.pointer.hover_pos().unwrap_or_default()) {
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
            // Each wheel click (delta ≈ ±10–50) changes zoom by a small factor.
            // Positive delta (scroll up / forward) = zoom in.
            self.zoom = (self.zoom * (1.0 + ctrl_scroll * 0.1)).clamp(0.05, 20.0);
        }

        // ── Per-viewport render + input ───────────────────────────────────────
        let mut dirty_axial    = false;
        let mut dirty_coronal  = false;
        let mut dirty_sagittal = false;

        const LABELS: [&str; 3] = ["Axial", "Coronal", "Sagittal"];

        for vp_idx in 0..3usize {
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
                    // Coronal and sagittal are flipped vertically so that superior
                    // is at the top.  pv_mm is adjusted so the cursor voxel stays
                    // centred in the viewport after the flip.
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
                draw_structure_overlays(
                    &painter,
                    &self.structures,
                    self.structure_masks.as_ref(),
                    plane,
                    self.cursor,
                    vol_dims.unwrap_or((0, 0, 0)),
                    spacing,
                    self.iop,
                    origin,
                    scale,
                    v_flip,
                    phys_h,
                );
            }

            // Crosshair — always at viewport centre.
            let center     = rect.center();
            let ch_stroke  = Stroke::new(1.0, Color32::from_rgb(255, 220, 0));
            let gap        = 8.0_f32; // small gap around the crosshair centre
            painter.line_segment(
                [Pos2::new(rect.min.x, center.y), Pos2::new(center.x - gap, center.y)],
                ch_stroke,
            );
            painter.line_segment(
                [Pos2::new(center.x + gap, center.y), Pos2::new(rect.max.x, center.y)],
                ch_stroke,
            );
            painter.line_segment(
                [Pos2::new(center.x, rect.min.y), Pos2::new(center.x, center.y - gap)],
                ch_stroke,
            );
            painter.line_segment(
                [Pos2::new(center.x, center.y + gap), Pos2::new(center.x, rect.max.y)],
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
                            dirty_axial = true;
                        }
                        Plane::Coronal => {
                            self.cursor.y = (self.cursor.y + step)
                                .clamp(0.0, ny.saturating_sub(1) as f32);
                            dirty_coronal = true;
                        }
                        Plane::Sagittal => {
                            self.cursor.x = (self.cursor.x + step)
                                .clamp(0.0, nx.saturating_sub(1) as f32);
                            dirty_sagittal = true;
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
                        painter.circle_stroke(
                            Pos2::new(sx, sy),
                            5.0,
                            Stroke::new(1.5, Color32::from_rgb(255, 80, 80)),
                        );
                    }
                }
            }

            // ── Input: drag ───────────────────────────────────────────────────
            // We use `interact` (not `allocate_rect`) because we already claimed
            // the full `avail` rect above.  Each viewport gets a stable id.
            let response = ui.interact(rect, ui.id().with(vp_idx), Sense::click_and_drag());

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
                                dirty_sagittal = true;
                                dirty_coronal  = true;
                            }
                            Plane::Coronal => {
                                self.cursor.x = (self.cursor.x - delta.x / (dx * scale))
                                    .clamp(0.0, nx.saturating_sub(1) as f32);
                                // + because viewport is flipped vertically
                                self.cursor.z = (self.cursor.z + delta.y / (dz * scale))
                                    .clamp(0.0, nz.saturating_sub(1) as f32);
                                dirty_sagittal = true;
                                dirty_axial    = true;
                            }
                            Plane::Sagittal => {
                                self.cursor.y = (self.cursor.y - delta.x / (dy * scale))
                                    .clamp(0.0, ny.saturating_sub(1) as f32);
                                // + because viewport is flipped vertically
                                self.cursor.z = (self.cursor.z + delta.y / (dz * scale))
                                    .clamp(0.0, nz.saturating_sub(1) as f32);
                                dirty_coronal = true;
                                dirty_axial   = true;
                            }
                        }
                    }
                }
            }

            // ── Right-drag: windowing ─────────────────────────────────────────
            // Horizontal → window width (contrast): right = wider, left = narrower.
            // Vertical   → window center (level):   up = higher, down = lower.
            if response.dragged_by(egui::PointerButton::Secondary) {
                let delta = response.drag_delta();
                self.window_width  = (self.window_width  + delta.x as f64 * 2.0).max(1.0);
                self.window_center -= delta.y as f64 * 2.0;
                dirty_axial    = true;
                dirty_coronal  = true;
                dirty_sagittal = true;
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
                            // For flipped planes the image v runs bottom→top, so
                            // invert v_mm before converting to a Z voxel index.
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
                            // Sample HU — borrow is released before markers.push
                            let hu = self.volume.as_ref().map(|v| v.data[[zi, yi, xi]]);
                            if let Some(hu) = hu {
                                self.markers.push(PointMarker {
                                    x_mm: xi as f32 * dx,
                                    y_mm: yi as f32 * dy,
                                    z_mm: zi as f32 * dz,
                                    hu,
                                });
                            }
                        }
                    }
                }
            }
        }

        // ── Info pane (bottom-right) ──────────────────────────────────────────
        {
            let painter = ui.painter().with_clip_rect(info_rect);
            painter.rect_filled(info_rect, 0.0, Color32::BLACK);
            painter.rect_stroke(info_rect, 0.0, Stroke::new(1.0, Color32::from_gray(55)), egui::StrokeKind::Outside);

            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(info_rect.shrink(8.0)));

            // ── X / Y / Z coordinate fields ──────────────────────────────────
            // ── Patient demographics ──────────────────────────────────────────
            if !self.patient_name.is_empty()
                || !self.patient_id.is_empty()
                || !self.birth_date.is_empty()
                || !self.sex.is_empty()
            {
                let dim = Color32::from_gray(140);
                egui::Grid::new("patient_grid")
                    .num_columns(2)
                    .spacing([6.0, 3.0])
                    .show(&mut child, |ui| {
                        if !self.patient_name.is_empty() {
                            ui.label(RichText::new("Name").color(dim).small());
                            ui.label(RichText::new(format_patient_name(&self.patient_name)).small());
                            ui.end_row();
                        }
                        if !self.patient_id.is_empty() {
                            ui.label(RichText::new("ID").color(dim).small());
                            ui.label(RichText::new(&self.patient_id).small());
                            ui.end_row();
                        }
                        if !self.birth_date.is_empty() {
                            ui.label(RichText::new("DOB").color(dim).small());
                            ui.label(RichText::new(format_dicom_date(&self.birth_date)).small());
                            ui.end_row();
                        }
                        if !self.sex.is_empty() {
                            ui.label(RichText::new("Sex").color(dim).small());
                            ui.label(RichText::new(&self.sex).small());
                            ui.end_row();
                        }
                    });
                child.separator();
            }

            // ── Registration overlay controls ─────────────────────────────────
            if self.reg_secondary.is_some() {
                let mut dirty_overlay = false;
                child.separator();
                child.label(RichText::new("Registration overlay").small().color(Color32::from_gray(180)));

                const BLUE_COL:  Color32 = Color32::from_rgb(0,   90, 255);
                const AMBER_COL: Color32 = Color32::from_rgb(255, 191,   0);

                // WC / WW for primary (blue)
                child.horizontal(|ui| {
                    ui.label(RichText::new("■").color(BLUE_COL).small());
                    ui.label(RichText::new("WC").small());
                    if ui.add(egui::DragValue::new(&mut self.window_center).speed(1.0)).changed() {
                        dirty_overlay = true;
                    }
                    ui.label(RichText::new("WW").small());
                    if ui.add(egui::DragValue::new(&mut self.window_width).speed(1.0).range(1.0..=f64::MAX)).changed() {
                        dirty_overlay = true;
                    }
                });

                // WC / WW for secondary (amber)
                child.horizontal(|ui| {
                    ui.label(RichText::new("■").color(AMBER_COL).small());
                    ui.label(RichText::new("WC").small());
                    if ui.add(egui::DragValue::new(&mut self.reg_secondary_wc).speed(1.0)).changed() {
                        dirty_overlay = true;
                    }
                    ui.label(RichText::new("WW").small());
                    if ui.add(egui::DragValue::new(&mut self.reg_secondary_ww).speed(1.0).range(1.0..=f64::MAX)).changed() {
                        dirty_overlay = true;
                    }
                });

                // Blend slider + visibility toggles
                child.horizontal(|ui| {
                    if ui.checkbox(&mut self.reg_show_primary, "").changed()   { dirty_overlay = true; }
                    ui.label(RichText::new("■").color(BLUE_COL).small());
                    if ui.add(
                        egui::Slider::new(&mut self.reg_blend, 0.0..=1.0)
                            .show_value(false)
                            .clamping(egui::SliderClamping::Always),
                    ).changed() { dirty_overlay = true; }
                    ui.label(RichText::new("■").color(AMBER_COL).small());
                    if ui.checkbox(&mut self.reg_show_secondary, "").changed() { dirty_overlay = true; }
                });

                if dirty_overlay {
                    dirty_axial = true; dirty_coronal = true; dirty_sagittal = true;
                }
                child.separator();
            }

            if !self.structures.is_empty() {
                child.label(RichText::new("ROIs").small().color(Color32::from_gray(180)));
                let avail_h = child.available_rect_before_wrap().height().min(140.0);
                let mut any_changed = false;
                egui::ScrollArea::vertical()
                    .max_height(avail_h)
                    .id_salt("roi_list_scroll")
                    .show(&mut child, |ui| {
                        egui::Grid::new("roi_rows")
                            .num_columns(5)
                            .spacing([6.0, 2.0])
                            .striped(true)
                            .show(ui, |ui| {
                                ui.label(RichText::new(" ").small().color(Color32::from_gray(110)));
                                ui.label(RichText::new(" ").small().color(Color32::from_gray(110)));
                                ui.label(RichText::new("Name").small().color(Color32::from_gray(110)));
                                ui.label(RichText::new("Type").small().color(Color32::from_gray(110)));
                                ui.label(RichText::new("Volume (cm^3)").small().color(Color32::from_gray(110)));
                                ui.end_row();

                                for (i, roi) in self.structures.iter_mut().enumerate() {
                                    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                                    ui.painter().rect_filled(rect, 1.0, roi.color);

                                    let mut vis = roi.visible;
                                    if ui.checkbox(&mut vis, "").changed() {
                                        roi.visible = vis;
                                        if let Some(touched) = self.structure_visibility_touched.get_mut(i) {
                                            *touched = true;
                                        }
                                        any_changed = true;
                                    }

                                    ui.label(RichText::new(&roi.name).small());

                                    let mut type_text = if roi.interpreted_type.is_empty() {
                                        "(n/a)".to_owned()
                                    } else {
                                        roi.interpreted_type.clone()
                                    };
                                    if self.structure_deferred_large.get(i).copied().unwrap_or(false) && !roi.visible {
                                        type_text.push_str(" [deferred]");
                                    }
                                    ui.label(RichText::new(type_text).small().color(Color32::from_gray(140)));

                                    let vol_text = match self.structure_volume_mm3.get(i).and_then(|v| *v) {
                                        Some(v) => format!("{:.2}", v / 1000.0),
                                        None if self.structure_deferred_large.get(i).copied().unwrap_or(false) && !roi.visible => "deferred".to_owned(),
                                        None => "-".to_owned(),
                                    };
                                    ui.label(RichText::new(vol_text).small().color(Color32::from_gray(140)));
                                    ui.end_row();
                                }
                            });
                    });
                if any_changed {
                    self.request_structure_cache_rebuild();
                }
                child.separator();
            }

            if let Some((done, total)) = self.structure_build_progress {
                if total > 0 {
                    let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
                    child.add(
                        egui::ProgressBar::new(frac)
                            .text(format!("Preparing contour cache… ROI {done} / {total}"))
                            .animate(done < total),
                    );
                } else {
                    child.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(RichText::new("Preparing contour cache…").small().weak());
                    });
                }
                child.separator();
            }

            // ── X / Y / Z coordinates (horizontal) ───────────────────────────
            if let Some((nz, ny, nx)) = vol_dims {
                let (dz, dy, dx) = spacing;
                let mut x_mm = self.cursor.x * dx;
                let mut y_mm = self.cursor.y * dy;
                let mut z_mm = self.cursor.z * dz;
                let label_color = Color32::from_gray(190);

                child.horizontal(|ui| {
                    ui.label(RichText::new("X").color(label_color));
                    if ui.add(egui::DragValue::new(&mut x_mm).suffix(" mm").speed(dx)).changed()
                        && dx > 0.0
                    {
                        self.cursor.x = (x_mm / dx).clamp(0.0, nx.saturating_sub(1) as f32);
                        dirty_axial = true; dirty_coronal = true; dirty_sagittal = true;
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new("Y").color(label_color));
                    if ui.add(egui::DragValue::new(&mut y_mm).suffix(" mm").speed(dy)).changed()
                        && dy > 0.0
                    {
                        self.cursor.y = (y_mm / dy).clamp(0.0, ny.saturating_sub(1) as f32);
                        dirty_axial = true; dirty_coronal = true; dirty_sagittal = true;
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new("Z").color(label_color));
                    if ui.add(egui::DragValue::new(&mut z_mm).suffix(" mm").speed(dz)).changed()
                        && dz > 0.0
                    {
                        self.cursor.z = (z_mm / dz).clamp(0.0, nz.saturating_sub(1) as f32);
                        dirty_axial = true; dirty_coronal = true; dirty_sagittal = true;
                    }
                });
            }

            // ── Point marker table ────────────────────────────────────────────
            if !self.markers.is_empty() {
                child.separator();

                // Header row
                egui::Grid::new("marker_header")
                    .num_columns(5)
                    .spacing([4.0, 2.0])
                    .show(&mut child, |ui| {
                        for h in ["X mm", "Y mm", "Z mm", "HU", ""] {
                            ui.label(RichText::new(h).color(Color32::from_gray(120)).small());
                        }
                        ui.end_row();
                    });

                // Snapshot marker data so closures don't borrow self
                let marker_data: Vec<(f32, f32, f32, f32)> = self.markers.iter()
                    .map(|m| (m.x_mm, m.y_mm, m.z_mm, m.hu))
                    .collect();

                let avail_h = child.available_rect_before_wrap().height();
                let mut to_delete: Option<usize> = None;
                let mut to_jump:   Option<usize> = None;
                egui::ScrollArea::vertical()
                    .max_height(avail_h)
                    .id_salt("markers_scroll")
                    .show(&mut child, |ui| {
                        egui::Grid::new("marker_rows")
                            .num_columns(5)
                            .spacing([4.0, 2.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for (i, (x, y, z, hu)) in marker_data.iter().enumerate() {
                                    // Data cells carry a click sense so the row
                                    // can detect double-clicks for jumping.
                                    let r = [
                                        ui.add(egui::Label::new(RichText::new(format!("{x:.1}")).small()).sense(Sense::click())),
                                        ui.add(egui::Label::new(RichText::new(format!("{y:.1}")).small()).sense(Sense::click())),
                                        ui.add(egui::Label::new(RichText::new(format!("{z:.1}")).small()).sense(Sense::click())),
                                        ui.add(egui::Label::new(RichText::new(format!("{hu:.0}")).small()).sense(Sense::click())),
                                    ];
                                    if ui.small_button("×").clicked() {
                                        to_delete = Some(i);
                                    }
                                    if r.iter().any(|r| r.double_clicked()) {
                                        to_jump = Some(i);
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                if let Some(i) = to_delete {
                    self.markers.remove(i);
                }
                if let Some(i) = to_jump {
                    if let Some((nz, ny, nx)) = vol_dims {
                        let (dz, dy, dx) = spacing;
                        let (x, y, z, _) = marker_data[i];
                        if dx > 0.0 && dy > 0.0 && dz > 0.0 {
                            self.cursor.x = (x / dx).clamp(0.0, nx.saturating_sub(1) as f32);
                            self.cursor.y = (y / dy).clamp(0.0, ny.saturating_sub(1) as f32);
                            self.cursor.z = (z / dz).clamp(0.0, nz.saturating_sub(1) as f32);
                            dirty_axial = true; dirty_coronal = true; dirty_sagittal = true;
                        }
                    }
                }
            }
        }

        // ── Propagate dirty flags ─────────────────────────────────────────────
        if dirty_axial    { self.viewports[0].invalidate(); }
        if dirty_coronal  { self.viewports[1].invalidate(); }
        if dirty_sagittal { self.viewports[2].invalidate(); }
    }
}

// ---------------------------------------------------------------------------
// Free helpers (no self borrow, pure functions)
// ---------------------------------------------------------------------------

/// Format a DICOM DS patient name (e.g. `"SMITH^JOHN^A"`) for display.
/// Replaces `^` separators with spaces and trims trailing whitespace.
fn format_patient_name(raw: &str) -> String {
    let formatted = raw.replace('^', " ");
    // Collapse multiple spaces and trim
    formatted.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Format a raw DICOM date string `YYYYMMDD` as `DD.MM.YYYY`.
/// Returns the original string unchanged if it doesn't match the expected length.
fn format_dicom_date(raw: &str) -> String {
    let s = raw.trim();
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) {
        format!("{}.{}.{}", &s[6..8], &s[4..6], &s[0..4])
    } else {
        s.to_owned()
    }
}

// ---------------------------------------------------------------------------
// Registration overlay compositing
// ---------------------------------------------------------------------------

/// Parameters for the per-pixel registration overlay compositing.
/// All fields must be `Send` so they can be moved into the rayon closure.
struct RegOverlayParams {
    secondary_vol: Arc<ImageVolume>,
    secondary_iop: [f32; 6],
    /// Primary-space → secondary-space transform (inverse of the REG matrix).
    matrix_inv:    [[f32; 4]; 4],
    secondary_wc:  f64,
    secondary_ww:  f64,
    blend:         f32,
    show_primary:  bool,
    show_secondary: bool,
}

#[inline]
fn reg_cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn reg_dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Bilinear sample of a volume at fractional voxel position (c, r) on slice z.
fn reg_sample_bilinear(vol: &ImageVolume, z: usize, c: f32, r: f32) -> f64 {
    let rows = vol.rows() as isize;
    let cols = vol.cols() as isize;
    let c0 = c.floor() as isize;
    let r0 = r.floor() as isize;
    let c1 = c0 + 1;
    let r1 = r0 + 1;
    let tc = (c - c.floor()) as f64;
    let tr = (r - r.floor()) as f64;
    let s = |ri: isize, ci: isize| -> f64 {
        if ri < 0 || ri >= rows || ci < 0 || ci >= cols { return 0.0; }
        vol.axial_slice(z)[[ri as usize, ci as usize]] as f64
    };
    s(r0,c0)*(1.0-tr)*(1.0-tc) + s(r0,c1)*(1.0-tr)*tc
    + s(r1,c0)*tr*(1.0-tc)     + s(r1,c1)*tr*tc
}

/// Build a composited (blue primary + amber secondary) slice image.
///
/// For every pixel the function:
/// 1. Maps screen coords → primary voxel → patient coords (via primary IOP + origin)
/// 2. Applies `ov.matrix_inv` → secondary patient coords
/// 3. Looks up the secondary voxel via bilinear interpolation
/// 4. Composites blue (primary) and amber (secondary) using the blend weight
fn extract_slice_image_overlay(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    primary_wc: f64,
    primary_ww: f64,
    ov: &RegOverlayParams,
) -> egui::ColorImage {
    use rayon::prelude::*;

    // ── Extract the primary slice data ────────────────────────────────────────
    let (rows, cols, primary_data): (usize, usize, Vec<f32>) = match plane {
        Plane::Axial => {
            let s = vol.axial_slice(cursor.axial_index());
            let r = s.shape()[0]; let c = s.shape()[1];
            (r, c, s.as_slice().unwrap_or(&[]).to_vec())
        }
        Plane::Coronal => {
            let s = vol.coronal_slice(cursor.coronal_index());
            (s.shape()[0], s.shape()[1], s.into_raw_vec_and_offset().0)
        }
        Plane::Sagittal => {
            let s = vol.sagittal_slice(cursor.sagittal_index());
            (s.shape()[0], s.shape()[1], s.into_raw_vec_and_offset().0)
        }
    };

    // ── Primary geometry ──────────────────────────────────────────────────────
    let (dz, dy, dx) = vol.spacing;
    let origin       = vol.origin;
    let col_dir = [primary_iop[0], primary_iop[1], primary_iop[2]]; // direction of increasing col
    let row_dir = [primary_iop[3], primary_iop[4], primary_iop[5]]; // direction of increasing row
    let normal  = reg_cross3(col_dir, row_dir);

    // ── Secondary geometry ────────────────────────────────────────────────────
    let sec_iop     = ov.secondary_iop;
    let sec_col_dir = [sec_iop[0], sec_iop[1], sec_iop[2]];
    let sec_row_dir = [sec_iop[3], sec_iop[4], sec_iop[5]];
    let sec_normal  = reg_cross3(sec_col_dir, sec_row_dir);
    let (sec_dz, sec_dy, sec_dx) = ov.secondary_vol.spacing;
    let sec_origin  = ov.secondary_vol.origin;
    let sec_nz      = ov.secondary_vol.n_slices();

    // ── Window/level ─────────────────────────────────────────────────────────
    let p_lower = primary_wc - primary_ww / 2.0;
    let p_range = primary_ww.max(1.0);
    let s_lower = ov.secondary_wc - ov.secondary_ww / 2.0;
    let s_range = ov.secondary_ww.max(1.0);

    let m = ov.matrix_inv;

    let pixels: Vec<egui::epaint::Color32> = (0..(rows * cols))
        .into_par_iter()
        .map(|idx| {
            let sr = idx / cols; // screen row
            let sc = idx % cols; // screen col

            // Primary voxel coordinates.
            let (xv, yv, zv) = match plane {
                Plane::Axial    => (sc, sr, cursor.axial_index()),
                Plane::Coronal  => (sc, cursor.coronal_index(), sr),
                Plane::Sagittal => (cursor.sagittal_index(), sc, sr),
            };

            // Primary HU → normalised intensity.
            let p_hu   = primary_data[sr * cols + sc];
            let p_norm = ((p_hu as f64 - p_lower) / p_range).clamp(0.0, 1.0);

            // Primary voxel → patient coordinates.
            let px = origin[0] + xv as f32 * dx * col_dir[0]
                               + yv as f32 * dy * row_dir[0]
                               + zv as f32 * dz * normal[0];
            let py = origin[1] + xv as f32 * dx * col_dir[1]
                               + yv as f32 * dy * row_dir[1]
                               + zv as f32 * dz * normal[1];
            let pz = origin[2] + xv as f32 * dx * col_dir[2]
                               + yv as f32 * dy * row_dir[2]
                               + zv as f32 * dz * normal[2];

            // Apply M_inv: primary patient → secondary patient space.
            let sx = m[0][0]*px + m[0][1]*py + m[0][2]*pz + m[0][3];
            let sy = m[1][0]*px + m[1][1]*py + m[1][2]*pz + m[1][3];
            let sz = m[2][0]*px + m[2][1]*py + m[2][2]*pz + m[2][3];

            // Secondary patient → voxel index.
            let sec_off = [sx - sec_origin[0], sy - sec_origin[1], sz - sec_origin[2]];
            let sec_z_f = reg_dot3(sec_off, sec_normal) / sec_dz;
            let sec_z   = sec_z_f.round() as isize;

            let s_norm: f64 = if sec_z < 0 || sec_z as usize >= sec_nz {
                0.0
            } else {
                let sec_z_us = sec_z as usize;
                // IPP of this secondary slice (uniformly spaced from origin).
                let sz_ipp = [
                    sec_origin[0] + sec_z_us as f32 * sec_dz * sec_normal[0],
                    sec_origin[1] + sec_z_us as f32 * sec_dz * sec_normal[1],
                    sec_origin[2] + sec_z_us as f32 * sec_dz * sec_normal[2],
                ];
                let off2 = [sx - sz_ipp[0], sy - sz_ipp[1], sz - sz_ipp[2]];
                let sec_c = reg_dot3(off2, sec_col_dir) / sec_dx;
                let sec_r = reg_dot3(off2, sec_row_dir) / sec_dy;
                let hu = reg_sample_bilinear(&ov.secondary_vol, sec_z_us, sec_c, sec_r);
                ((hu - s_lower) / s_range).clamp(0.0, 1.0)
            };

            // Blend weights.
            let (fw, sw) = match (ov.show_primary, ov.show_secondary) {
                (true,  true)  => ((1.0 - ov.blend) as f64, ov.blend as f64),
                (true,  false) => (1.0, 0.0),
                (false, true)  => (0.0, 1.0),
                (false, false) => (0.0, 0.0),
            };

            // Blue = primary, amber = secondary.
            let r = (               1.0  * s_norm * sw).clamp(0.0, 1.0);
            let g = (0.35 * p_norm * fw + 0.75 * s_norm * sw).clamp(0.0, 1.0);
            let b = (1.0  * p_norm * fw                     ).clamp(0.0, 1.0);

            egui::epaint::Color32::from_rgb(
                (r * 255.0) as u8,
                (g * 255.0) as u8,
                (b * 255.0) as u8,
            )
        })
        .collect();

    egui::ColorImage {
        size:        [cols, rows],
        pixels,
        source_size: egui::epaint::vec2(cols as f32, rows as f32),
    }
}

/// Extract the appropriate 2-D slice from the volume and apply W/L windowing.
fn extract_slice_image(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    cursor: Cursor3D,
    plane: Plane,
    wc: f64,
    ww: f64,
    overlay: Option<&RegOverlayParams>,
) -> egui::ColorImage {
    if let Some(ov) = overlay {
        return extract_slice_image_overlay(vol, primary_iop, cursor, plane, wc, ww, ov);
    }
    match plane {
        Plane::Axial => {
            let slice = vol.axial_slice(cursor.axial_index());
            let rows  = slice.shape()[0];
            let cols  = slice.shape()[1];
            hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
        }
        Plane::Coronal => {
            let slice = vol.coronal_slice(cursor.coronal_index());
            let rows  = slice.shape()[0];
            let cols  = slice.shape()[1];
            hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
        }
        Plane::Sagittal => {
            let slice = vol.sagittal_slice(cursor.sagittal_index());
            let rows  = slice.shape()[0];
            let cols  = slice.shape()[1];
            hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
        }
    }
}

/// Physical size of a plane's image in mm: `(width_mm, height_mm)`.
///
/// `spacing` is `(dz, dy, dx)` in mm.
#[inline]
fn plane_phys_size(
    plane: Plane,
    nz: usize, ny: usize, nx: usize,
    (dz, dy, dx): (f32, f32, f32),
) -> (f32, f32) {
    match plane {
        Plane::Axial    => (nx as f32 * dx, ny as f32 * dy),
        Plane::Coronal  => (nx as f32 * dx, nz as f32 * dz),
        Plane::Sagittal => (ny as f32 * dy, nz as f32 * dz),
    }
}

/// Scale factor (screen pixels per mm) that fits the physical image into
/// `rect` while preserving the correct physical aspect ratio.
#[inline]
fn fit_scale_phys(phys_w: f32, phys_h: f32, rect: Rect) -> f32 {
    if phys_w <= 0.0 || phys_h <= 0.0 {
        return 1.0;
    }
    (rect.width() / phys_w).min(rect.height() / phys_h)
}

/// The in-plane cursor position in mm, used to pan the image so the cursor
/// maps to the viewport centre.
///
/// Returns `(u_mm, v_mm)` where u is horizontal and v is vertical on screen.
/// `spacing` is `(dz, dy, dx)` in mm.
#[inline]
fn in_plane_cursor_mm(
    cursor: Cursor3D,
    plane: Plane,
    (dz, dy, dx): (f32, f32, f32),
) -> (f32, f32) {
    match plane {
        Plane::Axial    => (cursor.x * dx, cursor.y * dy),
        Plane::Coronal  => (cursor.x * dx, cursor.z * dz),
        Plane::Sagittal => (cursor.y * dy, cursor.z * dz),
    }
}

fn draw_structure_overlays(
    painter: &egui::Painter,
    structures: &[RtStructure],
    structure_masks: Option<&StructureMaskCache>,
    plane: Plane,
    cursor: Cursor3D,
    target_dims: (usize, usize, usize),
    (dz, dy, dx): (f32, f32, f32),
    _target_iop: Option<[f32; 6]>,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
) {
    if structures.is_empty() {
        return;
    }

    for (si, structure) in structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }

        if let Some(cache) = structure_masks {
            if let Some(occupancy) = cache.per_structure.get(si).and_then(|c| c.as_ref()) {
                if draw_cached_occupancy_boundary(
                    painter,
                    occupancy,
                    plane,
                    cursor,
                    target_dims,
                    (dz, dy, dx),
                    origin,
                    scale,
                    v_flip,
                    phys_h,
                    structure.color,
                ) {
                    continue;
                }
            }
        }

        // Fallback: direct geometric contour intersection (used while cache
        // is still building or for structures that have no cache entry yet).
        let (slice_mm, tolerance_mm) = match plane {
            Plane::Axial => (cursor.z * dz, dz.max(0.5)),
            Plane::Coronal => (cursor.y * dy, dy.max(0.5)),
            Plane::Sagittal => (cursor.x * dx, dx.max(0.5)),
        };

        let polylines_mm = match plane {
            Plane::Axial => structure.intersect_axial(slice_mm, tolerance_mm),
            Plane::Coronal => structure.intersect_coronal(slice_mm, tolerance_mm),
            Plane::Sagittal => structure.intersect_sagittal(slice_mm, tolerance_mm),
        };

        for poly in polylines_mm {
            if poly.len() >= 2 {
                let mut screen_pts = Vec::with_capacity(poly.len() + 1);
                for [u_mm, v_mm_raw] in &poly {
                    screen_pts.push(map_plane_mm_to_screen(
                        *u_mm,
                        *v_mm_raw,
                        origin,
                        scale,
                        v_flip,
                        phys_h,
                    ));
                }
                if screen_pts.first() != screen_pts.last() {
                    if let Some(first) = screen_pts.first().copied() {
                        screen_pts.push(first);
                    }
                }
                painter.add(egui::Shape::line(
                    screen_pts,
                    Stroke::new(1.5, structure.color),
                ));
            }
        }
    }
}

fn _structure_max_normal_span_mm(structure: &RtStructure, normal: [f32; 3]) -> f32 {
    let mut max_span = 0.0f32;

    for contour in &structure.contours {
        if contour.is_empty() {
            continue;
        }
        let mut min_t = f32::INFINITY;
        let mut max_t = f32::NEG_INFINITY;
        for p in contour {
            let t = p[0] * normal[0] + p[1] * normal[1] + p[2] * normal[2];
            min_t = min_t.min(t);
            max_t = max_t.max(t);
        }
        if min_t.is_finite() && max_t.is_finite() {
            max_span = max_span.max(max_t - min_t);
        }
    }

    max_span
}


#[inline]
fn slice_normal_from_iop(iop: [f32; 6]) -> [f32; 3] {
    let r = [iop[0], iop[1], iop[2]];
    let c = [iop[3], iop[4], iop[5]];
    [
        r[1] * c[2] - r[2] * c[1],
        r[2] * c[0] - r[0] * c[2],
        r[0] * c[1] - r[1] * c[0],
    ]
}

#[inline]
fn map_plane_mm_to_screen(
    u_mm: f32,
    v_mm_raw: f32,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
) -> Pos2 {
    let v_mm = if v_flip { phys_h - v_mm_raw } else { v_mm_raw };
    Pos2::new(origin.x + u_mm * scale, origin.y + v_mm * scale)
}

impl MprViewer {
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
                    StructureBuildMsg::RoiReady { generation, index, occupancy: cache }
                        if generation == self.structure_build_generation =>
                    {
                        if self.structure_volume_mm3.len() <= index {
                            self.structure_volume_mm3.resize(index + 1, None);
                        }
                        if let Some(global_cache) = self.structure_masks.as_mut() {
                            self.structure_volume_mm3[index] = Some(cache.voxel_mm3);
                            if index < global_cache.per_structure.len() {
                                global_cache.per_structure[index] = Some(cache);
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

        let has_any_cached = self
            .structure_masks
            .as_ref()
            .map(|c| c.per_structure.iter().any(|e| e.is_some()))
            .unwrap_or(false);

        // Initial async warmup: activate non-deferred ROIs.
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

fn build_structure_slice_cache_with_progress(
    structures: &[RtStructure],
    build_flags: &[bool],
    dims: (usize, usize, usize),
    spacing: (f32, f32, f32),
    generation: u64,
    tx: &mpsc::Sender<StructureBuildMsg>,
) {
    let (nz, ny, nx) = dims;
    let (dz, dy, dx) = spacing;
    let total = structures.len();
    let done = Arc::new(AtomicUsize::new(0));
    let tx_progress = tx.clone();

    let _: Vec<()> = structures
        .par_iter()
        .enumerate()
        .map_init(
            || tx_progress.clone(),
            |tx_local, (idx, structure)| {
                if !build_flags.get(idx).copied().unwrap_or(false) {
                    return;
                }
                if dz <= 0.0 || dy <= 0.0 || dx <= 0.0 || nz == 0 || ny == 0 || nx == 0 {
                    return;
                }

                let resolved_contours = resolve_contour_sampling(structure);
                let target_lattice = TargetCacheLattice {
                    dims: (nz, ny, nx),
                    spacing: (dz, dy, dx),
                };

                if let Some(target_occupancy) = build_target_occupancy_from_sampling_geometry(
                    structure,
                    &resolved_contours,
                    target_lattice,
                ) {
                    let _ = tx_local.send(StructureBuildMsg::RoiReady {
                        generation,
                        index: idx,
                        occupancy: target_occupancy,
                    });

                    let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = tx_local.send(StructureBuildMsg::Progress {
                        generation,
                        done: completed,
                        total,
                    });
                    return;
                }

                // ── Fallback raster path ─────────────────────────────────
                // This path is used for BRTO contours and for structures
                // whose SPPC metadata is incomplete. The occupancy mask is
                // indexed in CT grid coordinates.
                //
                // The mask is always indexed in CT grid (nz × ny × nx) with
                // CT spacing.  Each contour's filled pixels are converted back
                // to patient-XYZ and mapped to the CT grid cell.
                let target_occupancy = match rasterize_resolved_contours_to_target_occupancy(
                    &structure.name,
                    &resolved_contours,
                    target_lattice,
                ) {
                    Some(occupancy) => occupancy,
                    None => {
                        let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                        let _ = tx_local.send(StructureBuildMsg::Progress {
                            generation,
                            done: completed,
                            total,
                        });
                        return;
                    }
                };

                let _ = tx_local.send(StructureBuildMsg::RoiReady {
                    generation,
                    index: idx,
                    occupancy: target_occupancy,
                });

                let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                let _ = tx_local.send(StructureBuildMsg::Progress {
                    generation,
                    done: completed,
                    total,
                });
            },
        )
        .collect();
}

fn build_target_occupancy_from_sampling_geometry(
    _structure: &RtStructure,
    resolved_contours: &[ResolvedContourSampling],
    _target_lattice: TargetCacheLattice,
) -> Option<StructureOccupancy> {
    let native_lattice = derive_structure_native_lattice(resolved_contours)?;
    rasterize_structure_to_native_occupancy(
        resolved_contours,
        native_lattice,
    )
}

fn rasterize_structure_to_native_occupancy(
    resolved_contours: &[ResolvedContourSampling],
    native_lattice: StructureNativeLattice,
) -> Option<StructureOccupancy> {
    let iop = native_lattice.image_orientation;
    let ipp = native_lattice.image_position;
    let (ps_row, ps_col) = native_lattice.pixel_spacing;
    let slice_spacing = native_lattice.slice_spacing;
    if ps_row <= 0.0 || ps_col <= 0.0 {
        return None;
    }

    let row_dir = normalize3([iop[0], iop[1], iop[2]]);
    let col_dir = normalize3([iop[3], iop[4], iop[5]]);
    let slice_fill_ranges = contour_slice_fill_ranges(resolved_contours, slice_spacing);

    let mut min_slice = i32::MAX;
    let mut max_slice = i32::MIN;
    let mut min_row = i32::MAX;
    let mut max_row = i32::MIN;
    let mut min_col = i32::MAX;
    let mut max_col = i32::MIN;

    for (contour_idx, resolved) in resolved_contours.iter().enumerate() {
        if resolved.points_mm.len() < 3 {
            continue;
        }

        let poly_uv = project_points_to_plane_uv(&resolved.points_mm, ipp, row_dir, col_dir, ps_row, ps_col);

        if poly_uv.len() < 3 {
            continue;
        }

        let (slice_start, slice_end) = slice_fill_ranges[contour_idx];
        min_slice = min_slice.min(slice_start);
        max_slice = max_slice.max(slice_end);

        let (mut min_u, mut max_u, mut min_v, mut max_v) = (
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
        );
        for (u, v) in &poly_uv {
            min_u = min_u.min(*u);
            max_u = max_u.max(*u);
            min_v = min_v.min(*v);
            max_v = max_v.max(*v);
        }

        let u0 = min_u.floor() as i32;
        let u1 = max_u.ceil() as i32;
        let v0 = min_v.floor() as i32;
        let v1 = max_v.ceil() as i32;
        min_col = min_col.min(u0);
        max_col = max_col.max(u1);
        min_row = min_row.min(v0);
        max_row = max_row.max(v1);
    }

    if min_slice > max_slice || min_row > max_row || min_col > max_col {
        return None;
    }

    let shape = NativeOccupancyShape {
        slice_start: min_slice,
        row_start: min_row,
        col_start: min_col,
        slices: (max_slice - min_slice + 1) as usize,
        rows: (max_row - min_row + 1) as usize,
        cols: (max_col - min_col + 1) as usize,
    };
    let mut filled_cells = vec![0u8; shape.slices * shape.rows * shape.cols];
    let mut filled_count = 0usize;

    for (contour_idx, resolved) in resolved_contours.iter().enumerate() {
        if resolved.points_mm.len() < 3 {
            continue;
        }

        let poly_uv = project_points_to_plane_uv(&resolved.points_mm, ipp, row_dir, col_dir, ps_row, ps_col);

        if poly_uv.len() < 3 {
            continue;
        }

        let (slice_start, slice_end) = slice_fill_ranges[contour_idx];

        let (mut min_u, mut max_u, mut min_v, mut max_v) = (
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
        );
        for (u, v) in &poly_uv {
            min_u = min_u.min(*u);
            max_u = max_u.max(*u);
            min_v = min_v.min(*v);
            max_v = max_v.max(*v);
        }

        let u0 = min_u.floor() as i32;
        let u1 = max_u.ceil() as i32;
        let v0 = min_v.floor() as i32;
        let v1 = max_v.ceil() as i32;

        for vv in v0..=v1 {
            for uu in u0..=u1 {
                if point_in_polygon(uu as f32 + 0.5, vv as f32 + 0.5, &poly_uv) {
                    let row_local = (vv - shape.row_start) as usize;
                    let col_local = (uu - shape.col_start) as usize;
                    for slice_index in slice_start..=slice_end {
                        let slice_local = (slice_index - shape.slice_start) as usize;
                        let idx = slice_local * shape.rows * shape.cols
                            + row_local * shape.cols
                            + col_local;
                        if filled_cells[idx] == 0 {
                            filled_cells[idx] = 1;
                            filled_count += 1;
                        }
                    }
                }
            }
        }
    }

    Some(StructureOccupancy {
        lattice: OccupancyLattice::Native(native_lattice, shape),
        filled_cells,
        voxel_mm3: filled_count as f32 * ps_row * ps_col * slice_spacing,
    })
}

fn contour_slice_fill_ranges(
    resolved_contours: &[ResolvedContourSampling],
    slice_spacing: f32,
) -> Vec<(i32, i32)> {
    let mut contour_slice_indices: Vec<(usize, i32)> = resolved_contours
        .iter()
        .enumerate()
        .map(|(idx, resolved)| {
            (
                idx,
                (resolved.plane_offset_mm / slice_spacing).round() as i32,
            )
        })
        .collect();
    contour_slice_indices.sort_by_key(|&(_, slice_index)| slice_index);

    let mut grouped_planes: Vec<(i32, Vec<usize>)> = Vec::new();
    for (contour_idx, slice_index) in contour_slice_indices {
        match grouped_planes.last_mut() {
            Some((group_slice_index, contour_indices)) if *group_slice_index == slice_index => {
                contour_indices.push(contour_idx);
            }
            _ => grouped_planes.push((slice_index, vec![contour_idx])),
        }
    }

    let mut ranges = vec![(0, 0); resolved_contours.len()];
    for (group_idx, (slice_index, contour_indices)) in grouped_planes.iter().enumerate() {
        let start = if group_idx == 0 {
            *slice_index
        } else {
            midpoint_slice_index(grouped_planes[group_idx - 1].0, *slice_index) + 1
        };
        let end = if group_idx + 1 == grouped_planes.len() {
            *slice_index
        } else {
            midpoint_slice_index(*slice_index, grouped_planes[group_idx + 1].0)
        };
        for &contour_idx in contour_indices {
            ranges[contour_idx] = (start, end);
        }
    }

    ranges
}

fn midpoint_slice_index(a: i32, b: i32) -> i32 {
    (a + b).div_euclid(2)
}

fn project_native_occupancy_to_target_lattice(
    occupancy: &StructureOccupancy,
    target_lattice: TargetCacheLattice,
) -> Option<StructureOccupancy> {
    let OccupancyLattice::Native(native_lattice, shape) = occupancy.lattice else {
        return None;
    };
    let (nz, ny, nx) = target_lattice.dims;
    let (dz, dy, dx) = target_lattice.spacing;
    if nz == 0 || ny == 0 || nx == 0 || dz <= 0.0 || dy <= 0.0 || dx <= 0.0 {
        return None;
    }

    let iop = native_lattice.image_orientation;
    let ipp = native_lattice.image_position;
    let (ps_row, ps_col) = native_lattice.pixel_spacing;
    let slice_spacing = native_lattice.slice_spacing;
    let row_dir = normalize3([iop[0], iop[1], iop[2]]);
    let col_dir = normalize3([iop[3], iop[4], iop[5]]);
    let normal = normalize3(cross3(row_dir, col_dir));

    let mut filled_cells = vec![0u8; nz * ny * nx];
    let mut filled_count = 0usize;

    for slice in 0..shape.slices {
        for row in 0..shape.rows {
            for col in 0..shape.cols {
                let native_idx = slice * shape.rows * shape.cols + row * shape.cols + col;
                if occupancy.filled_cells[native_idx] == 0 {
                    continue;
                }

                let slice_index = shape.slice_start + slice as i32;
                let row_index = shape.row_start + row as i32;
                let col_index = shape.col_start + col as i32;

                let u = (col_index as f32 + 0.5) * ps_col;
                let v = (row_index as f32 + 0.5) * ps_row;
                let offset = (slice_index as f32 + 0.5) * slice_spacing;

                let px = ipp[0]
                    + col_dir[0] * u
                    + row_dir[0] * v
                    + normal[0] * offset;
                let py = ipp[1]
                    + col_dir[1] * u
                    + row_dir[1] * v
                    + normal[1] * offset;
                let pz = ipp[2]
                    + col_dir[2] * u
                    + row_dir[2] * v
                    + normal[2] * offset;

                let xi = (px / dx).round() as isize;
                let yi = (py / dy).round() as isize;
                let zi = (pz / dz).round() as isize;
                if xi < 0 || yi < 0 || zi < 0 {
                    continue;
                }
                let (xu, yu, zu) = (xi as usize, yi as usize, zi as usize);
                if zu >= nz || yu >= ny || xu >= nx {
                    continue;
                }
                let idx = zu * ny * nx + yu * nx + xu;
                if filled_cells[idx] == 0 {
                    filled_cells[idx] = 1;
                    filled_count += 1;
                }
            }
        }
    }

    Some(StructureOccupancy {
        lattice: OccupancyLattice::Target(target_lattice),
        filled_cells,
        voxel_mm3: filled_count as f32 * dx * dy * dz,
    })
}

fn rasterize_resolved_contours_to_target_occupancy(
    structure_label: &str,
    resolved_contours: &[ResolvedContourSampling],
    target_lattice: TargetCacheLattice,
) -> Option<StructureOccupancy> {
    let (nz, ny, nx) = target_lattice.dims;
    let (dz, dy, dx) = target_lattice.spacing;
    if nz == 0 || ny == 0 || nx == 0 || dz <= 0.0 || dy <= 0.0 || dx <= 0.0 {
        return None;
    }

    let mut mask = vec![0u8; nz * ny * nx];
    let mut voxel_count = 0usize;

    for resolved in resolved_contours {
        if resolved.points_mm.len() < 3 {
            continue;
        }
        rasterize_resolved_contour_into_target_mask(
            &mut mask,
            &mut voxel_count,
            target_lattice,
            structure_label,
            resolved,
        );
    }

    Some(StructureOccupancy {
        lattice: OccupancyLattice::Target(target_lattice),
        filled_cells: mask,
        voxel_mm3: voxel_count as f32 * dx * dy * dz,
    })
}

fn resolve_contour_sampling(structure: &RtStructure) -> Vec<ResolvedContourSampling> {
    let mut resolved = Vec::new();

    for (contour_index, points_mm) in structure.contours.iter().enumerate() {
        let Some(geometry) = structure.effective_sampling_geometry(contour_index).cloned() else {
            continue;
        };
        if points_mm.len() < 3 {
            continue;
        }

        let Some(plane_offset_mm) = structure
            .contour_sampling
            .get(contour_index)
            .and_then(|meta| meta.plane_offset_mm)
            .or_else(|| compute_contour_plane_offset_mm(points_mm, &geometry))
        else {
            eprintln!(
                "RTSTRUCT: contour resolution skipped for '{}' contour={} due to incomplete sampling geometry",
                structure.name,
                contour_index,
            );
            continue;
        };

        if let Some(normal_span_mm) = contour_normal_span_mm(points_mm, &geometry) {
            if normal_span_mm > 0.5 {
                eprintln!(
                    "RTSTRUCT: contour plane residual for '{}' contour={} is {:.6} mm",
                    structure.name,
                    contour_index,
                    normal_span_mm,
                );
            }
        }

        resolved.push(ResolvedContourSampling {
            contour_index,
            points_mm: points_mm.clone(),
            geometry,
            plane_offset_mm,
        });
    }

    resolved
}

fn derive_structure_native_lattice(
    resolved_contours: &[ResolvedContourSampling],
) -> Option<StructureNativeLattice> {
    let first = resolved_contours.first()?;
    let image_orientation = first.geometry.image_orientation?;
    let image_position = first.geometry.image_position?;
    let pixel_spacing = first.geometry.pixel_spacing?;
    let slice_spacing = first.geometry.slice_spacing.filter(|&v| v > 0.0)?;

    let lattice = StructureNativeLattice {
        image_orientation,
        image_position,
        pixel_spacing,
        slice_spacing,
    };

    for resolved in resolved_contours.iter().skip(1) {
        let Some(other_iop) = resolved.geometry.image_orientation else {
            return None;
        };
        let Some(other_spacing) = resolved.geometry.pixel_spacing else {
            return None;
        };
        let Some(other_slice_spacing) = resolved.geometry.slice_spacing else {
            return None;
        };
        if !approx_eq_iop(lattice.image_orientation, other_iop)
            || !approx_eq2(lattice.pixel_spacing, other_spacing)
            || (lattice.slice_spacing - other_slice_spacing).abs() > 1e-3
        {
            return None;
        }
    }

    Some(lattice)
}

fn compute_contour_plane_offset_mm(
    points_mm: &[[f32; 3]],
    geometry: &SamplingGeometry,
) -> Option<f32> {
    let ipp = geometry.image_position?;
    let normal = sampling_geometry_normal(geometry)?;
    let sum = points_mm.iter().fold(0.0f32, |acc, point| {
        acc + dot3(
            [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]],
            normal,
        )
    });
    Some(sum / points_mm.len() as f32)
}

fn contour_normal_span_mm(points_mm: &[[f32; 3]], geometry: &SamplingGeometry) -> Option<f32> {
    let ipp = geometry.image_position?;
    let normal = sampling_geometry_normal(geometry)?;
    let mut min_offset = f32::INFINITY;
    let mut max_offset = f32::NEG_INFINITY;
    for point in points_mm {
        let offset = dot3(
            [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]],
            normal,
        );
        min_offset = min_offset.min(offset);
        max_offset = max_offset.max(offset);
    }
    Some(max_offset - min_offset)
}

fn sampling_geometry_normal(geometry: &SamplingGeometry) -> Option<[f32; 3]> {
    let iop = geometry.image_orientation?;
    Some(normalize3(cross3(
        [iop[0], iop[1], iop[2]],
        [iop[3], iop[4], iop[5]],
    )))
}

fn approx_eq_iop(a: [f32; 6], b: [f32; 6]) -> bool {
    a.into_iter()
        .zip(b)
        .all(|(left, right)| (left - right).abs() <= 1e-4)
}

fn approx_eq2(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() <= 1e-4 && (a.1 - b.1).abs() <= 1e-4
}

fn rasterize_resolved_contour_into_target_mask(
    mask: &mut [u8],
    voxel_count: &mut usize,
    target_lattice: TargetCacheLattice,
    structure_label: &str,
    resolved: &ResolvedContourSampling,
) {
    let (nz, ny, nx) = target_lattice.dims;
    let (dz, dy, dx) = target_lattice.spacing;
    let Some(frame) = contour_plane_frame_from_resolved(resolved) else {
        return;
    };
    let poly_uv = project_points_to_plane_uv(
        &resolved.points_mm,
        frame.ipp,
        frame.row_dir,
        frame.col_dir,
        frame.ps_row,
        frame.ps_col,
    );
    if poly_uv.len() < 3 {
        return;
    }
    let is_oblique_source_plane = !is_identity_axial_iop(frame.iop);

    if is_oblique_source_plane {
        let first = resolved.points_mm[0];
        let mid = resolved.points_mm[resolved.points_mm.len() / 2];
        let (min_offset, max_offset) = contour_offset_range(&resolved.points_mm, frame.ipp, frame.normal);
        eprintln!(
            "RTSTRUCT DEBUG oblique contour plane: label={} contour={} points={} ipp=[{:.4}, {:.4}, {:.4}] normal=[{:.6}, {:.6}, {:.6}] offset_mm[min={:.6}, avg={:.6}, max={:.6}] sample0=[{:.4}, {:.4}, {:.4}] sample_mid=[{:.4}, {:.4}, {:.4}]",
            structure_label,
            resolved.contour_index,
            resolved.points_mm.len(),
            frame.ipp[0],
            frame.ipp[1],
            frame.ipp[2],
            frame.normal[0],
            frame.normal[1],
            frame.normal[2],
            min_offset,
            frame.contour_offset_mm,
            max_offset,
            first[0],
            first[1],
            first[2],
            mid[0],
            mid[1],
            mid[2]
        );
    }

    // ── Bounding box in pixel coords ────────────────────────────────────
    let ((u0, u1), (v0, v1)) = polygon_bounds_i32(&poly_uv);
    let mut first_filled_patient: Option<[f32; 3]> = None;

    for vv in v0..=v1 {
        for uu in u0..=u1 {
            if !point_in_polygon(uu as f32 + 0.5, vv as f32 + 0.5, &poly_uv) {
                continue;
            }
            // Patient-XYZ mm for this SPPC pixel centre:
            let [px, py, pz] = plane_uv_to_patient_mm(uu, vv, frame);
            if first_filled_patient.is_none() {
                first_filled_patient = Some([px, py, pz]);
            }

            // Map patient-XYZ to CT voxel index.
            let xi = (px / dx).round() as isize;
            let yi = (py / dy).round() as isize;
            let zi = (pz / dz).round() as isize;
            if xi < 0 || yi < 0 || zi < 0 { continue; }
            let (xu, yu, zu) = (xi as usize, yi as usize, zi as usize);
            if zu >= nz || yu >= ny || xu >= nx { continue; }
            let idx = zu * ny * nx + yu * nx + xu;
            if let Some(v) = mask.get_mut(idx) {
                if *v == 0 {
                    *v = 1;
                    *voxel_count += 1;
                }
            }
        }
    }

    if is_oblique_source_plane {
        let original = resolved.points_mm[0];
        let original_offset = dot3(
            [original[0] - frame.ipp[0], original[1] - frame.ipp[1], original[2] - frame.ipp[2]],
            frame.normal,
        );
        if let Some(reconstructed) = first_filled_patient {
            let reconstructed_offset = dot3(
                [
                    reconstructed[0] - frame.ipp[0],
                    reconstructed[1] - frame.ipp[1],
                    reconstructed[2] - frame.ipp[2],
                ],
                frame.normal,
            );
            eprintln!(
                "RTSTRUCT DEBUG oblique raster sample: label={} contour={} original=[{:.4}, {:.4}, {:.4}] original_offset_mm={:.6} reconstructed=[{:.4}, {:.4}, {:.4}] reconstructed_offset_mm={:.6}",
                structure_label,
                resolved.contour_index,
                original[0],
                original[1],
                original[2],
                original_offset,
                reconstructed[0],
                reconstructed[1],
                reconstructed[2],
                reconstructed_offset,
            );
        } else {
            eprintln!(
                "RTSTRUCT DEBUG oblique raster sample: label={} contour={} original=[{:.4}, {:.4}, {:.4}] original_offset_mm={:.6} reconstructed=<none>",
                structure_label,
                resolved.contour_index,
                original[0],
                original[1],
                original[2],
                original_offset,
            );
        }
    }
}

fn contour_plane_frame_from_resolved(
    resolved: &ResolvedContourSampling,
) -> Option<ContourPlaneFrame> {
    let geometry = &resolved.geometry;
    let iop = geometry.image_orientation?;
    let ipp = geometry.image_position?;
    let (ps_row, ps_col) = geometry.pixel_spacing?;
    let row_dir = normalize3([iop[0], iop[1], iop[2]]);
    let col_dir = normalize3([iop[3], iop[4], iop[5]]);
    let normal = normalize3(cross3(row_dir, col_dir));
    Some(ContourPlaneFrame {
        iop,
        ipp,
        row_dir,
        col_dir,
        normal,
        ps_row,
        ps_col,
        contour_offset_mm: resolved.plane_offset_mm,
    })
}

fn project_points_to_plane_uv(
    points_mm: &[[f32; 3]],
    ipp: [f32; 3],
    row_dir: [f32; 3],
    col_dir: [f32; 3],
    ps_row: f32,
    ps_col: f32,
) -> Vec<(f32, f32)> {
    let mut poly_uv = Vec::with_capacity(points_mm.len());
    for point in points_mm {
        let delta = [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]];
        let u = dot3(delta, col_dir) / ps_col;
        let v = dot3(delta, row_dir) / ps_row;
        poly_uv.push((u, v));
    }
    poly_uv
}

fn polygon_bounds_i32(poly_uv: &[(f32, f32)]) -> ((i32, i32), (i32, i32)) {
    let (mut min_u, mut max_u, mut min_v, mut max_v) = (
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
    );
    for (u, v) in poly_uv {
        min_u = min_u.min(*u);
        max_u = max_u.max(*u);
        min_v = min_v.min(*v);
        max_v = max_v.max(*v);
    }
    (
        (min_u.floor() as i32, max_u.ceil() as i32),
        (min_v.floor() as i32, max_v.ceil() as i32),
    )
}

fn plane_uv_to_patient_mm(uu: i32, vv: i32, frame: ContourPlaneFrame) -> [f32; 3] {
    let u = (uu as f32 + 0.5) * frame.ps_col;
    let v = (vv as f32 + 0.5) * frame.ps_row;
    [
        frame.ipp[0] + frame.col_dir[0] * u + frame.row_dir[0] * v + frame.normal[0] * frame.contour_offset_mm,
        frame.ipp[1] + frame.col_dir[1] * u + frame.row_dir[1] * v + frame.normal[1] * frame.contour_offset_mm,
        frame.ipp[2] + frame.col_dir[2] * u + frame.row_dir[2] * v + frame.normal[2] * frame.contour_offset_mm,
    ]
}

fn contour_offset_range(
    points_mm: &[[f32; 3]],
    ipp: [f32; 3],
    normal: [f32; 3],
) -> (f32, f32) {
    let mut min_offset = f32::INFINITY;
    let mut max_offset = f32::NEG_INFINITY;
    for point in points_mm {
        let offset = dot3(
            [point[0] - ipp[0], point[1] - ipp[1], point[2] - ipp[2]],
            normal,
        );
        min_offset = min_offset.min(offset);
        max_offset = max_offset.max(offset);
    }
    (min_offset, max_offset)
}

fn draw_cached_occupancy_boundary(
    painter: &egui::Painter,
    occupancy: &StructureOccupancy,
    plane: Plane,
    cursor: Cursor3D,
    target_dims: (usize, usize, usize),
    target_spacing: (f32, f32, f32),
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
    color: Color32,
) -> bool {
    let stroke = Stroke::new(1.25, color);
    let Some(segments) = extract_occupancy_segments_for_plane(
        occupancy,
        plane,
        cursor,
        target_dims,
        target_spacing,
    ) else {
        return false;
    };
    for (a, b) in segments {
        painter.line_segment(
            [
                map_plane_mm_to_screen(a[0], a[1], origin, scale, v_flip, phys_h),
                map_plane_mm_to_screen(b[0], b[1], origin, scale, v_flip, phys_h),
            ],
            stroke,
        );
    }
    true
}

fn extract_occupancy_segments_for_plane(
    occupancy: &StructureOccupancy,
    plane: Plane,
    cursor: Cursor3D,
    target_dims: (usize, usize, usize),
    target_spacing: (f32, f32, f32),
) -> Option<Vec<([f32; 2], [f32; 2])>> {
    match occupancy.lattice {
        OccupancyLattice::Target(target_lattice) => {
            Some(extract_target_occupancy_segments_for_plane(occupancy, target_lattice, plane, cursor))
        }
        OccupancyLattice::Native(native_lattice, shape) => {
            extract_native_occupancy_segments_for_plane(
                occupancy,
                native_lattice,
                shape,
                plane,
                cursor,
                target_dims,
                target_spacing,
            )
        }
    }
}

fn extract_target_occupancy_segments_for_plane(
    occupancy: &StructureOccupancy,
    target_lattice: TargetCacheLattice,
    plane: Plane,
    cursor: Cursor3D,
) -> Vec<([f32; 2], [f32; 2])> {
    let (nz, ny, nx) = target_lattice.dims;
    let (dz, dy, dx) = target_lattice.spacing;
    let mask = &occupancy.filled_cells;
    let mut plane_mask;
    let (width, height, u_step, v_step) = match plane {
        Plane::Axial => {
            let z = cursor.axial_index();
            if z >= nz {
                return Vec::new();
            }
            plane_mask = vec![0u8; ny * nx];
            for y in 0..ny {
                let src = z * ny * nx + y * nx;
                let dst = y * nx;
                plane_mask[dst..dst + nx].copy_from_slice(&mask[src..src + nx]);
            }
            (nx, ny, dx, dy)
        }
        Plane::Coronal => {
            let y = cursor.coronal_index();
            if y >= ny {
                return Vec::new();
            }
            plane_mask = vec![0u8; nz * nx];
            for z in 0..nz {
                for x in 0..nx {
                    plane_mask[z * nx + x] = mask[z * ny * nx + y * nx + x];
                }
            }
            (nx, nz, dx, dz)
        }
        Plane::Sagittal => {
            let x = cursor.sagittal_index();
            if x >= nx {
                return Vec::new();
            }
            plane_mask = vec![0u8; nz * ny];
            for z in 0..nz {
                for y in 0..ny {
                    plane_mask[z * ny + y] = mask[z * ny * nx + y * nx + x];
                }
            }
            (ny, nz, dy, dz)
        }
    };

    extract_boundary_segments_from_plane_mask(&plane_mask, width, height, u_step, v_step, 0.0, 0.0)
}

fn extract_native_occupancy_segments_for_plane(
    occupancy: &StructureOccupancy,
    native_lattice: StructureNativeLattice,
    shape: NativeOccupancyShape,
    plane: Plane,
    cursor: Cursor3D,
    target_dims: (usize, usize, usize),
    target_spacing: (f32, f32, f32),
) -> Option<Vec<([f32; 2], [f32; 2])>> {
    if !is_identity_axial_iop(native_lattice.image_orientation) {
        return extract_oblique_native_occupancy_segments_for_plane(
            occupancy,
            native_lattice,
            shape,
            plane,
            cursor,
            target_dims,
            target_spacing,
        );
    }

    let (dz, dy, dx) = target_spacing;
    let mut plane_mask;
    let (width, height, u_step, v_step, u_origin, v_origin, plane_mm) = match plane {
        Plane::Axial => {
            plane_mask = vec![0u8; shape.cols * shape.rows];
            (
                shape.rows,
                shape.cols,
                native_lattice.pixel_spacing.0,
                native_lattice.pixel_spacing.1,
                native_lattice.image_position[0] + shape.row_start as f32 * native_lattice.pixel_spacing.0,
                native_lattice.image_position[1] + shape.col_start as f32 * native_lattice.pixel_spacing.1,
                cursor.z * dz,
            )
        }
        Plane::Coronal => {
            plane_mask = vec![0u8; shape.slices * shape.rows];
            (
                shape.rows,
                shape.slices,
                native_lattice.pixel_spacing.0,
                native_lattice.slice_spacing,
                native_lattice.image_position[0] + shape.row_start as f32 * native_lattice.pixel_spacing.0,
                native_lattice.image_position[2] + shape.slice_start as f32 * native_lattice.slice_spacing,
                cursor.y * dy,
            )
        }
        Plane::Sagittal => {
            plane_mask = vec![0u8; shape.slices * shape.cols];
            (
                shape.cols,
                shape.slices,
                native_lattice.pixel_spacing.1,
                native_lattice.slice_spacing,
                native_lattice.image_position[1] + shape.col_start as f32 * native_lattice.pixel_spacing.1,
                native_lattice.image_position[2] + shape.slice_start as f32 * native_lattice.slice_spacing,
                cursor.x * dx,
            )
        }
    };

    for slice in 0..shape.slices {
        for row in 0..shape.rows {
            for col in 0..shape.cols {
                let native_idx = slice * shape.rows * shape.cols + row * shape.cols + col;
                if occupancy.filled_cells[native_idx] == 0 {
                    continue;
                }

                match plane {
                    Plane::Axial => {
                        let z0 = native_lattice.image_position[2]
                            + (shape.slice_start + slice as i32) as f32 * native_lattice.slice_spacing;
                        let z1 = z0 + native_lattice.slice_spacing;
                        if plane_mm >= z0 && plane_mm <= z1 {
                            plane_mask[col * shape.rows + row] = 1;
                        }
                    }
                    Plane::Coronal => {
                        let y0 = native_lattice.image_position[1]
                            + (shape.col_start + col as i32) as f32 * native_lattice.pixel_spacing.1;
                        let y1 = y0 + native_lattice.pixel_spacing.1;
                        if plane_mm >= y0 && plane_mm <= y1 {
                            plane_mask[slice * shape.rows + row] = 1;
                        }
                    }
                    Plane::Sagittal => {
                        let x0 = native_lattice.image_position[0]
                            + (shape.row_start + row as i32) as f32 * native_lattice.pixel_spacing.0;
                        let x1 = x0 + native_lattice.pixel_spacing.0;
                        if plane_mm >= x0 && plane_mm <= x1 {
                            plane_mask[slice * shape.cols + col] = 1;
                        }
                    }
                }
            }
        }
    }

    Some(extract_boundary_segments_from_plane_mask(
        &plane_mask,
        width,
        height,
        u_step,
        v_step,
        u_origin,
        v_origin,
    ))
}

fn extract_oblique_native_occupancy_segments_for_plane(
    occupancy: &StructureOccupancy,
    native_lattice: StructureNativeLattice,
    shape: NativeOccupancyShape,
    plane: Plane,
    cursor: Cursor3D,
    _target_dims: (usize, usize, usize),
    target_spacing: (f32, f32, f32),
) -> Option<Vec<([f32; 2], [f32; 2])>> {
    let plane_mm = match plane {
        Plane::Axial => cursor.z * target_spacing.0,
        Plane::Coronal => cursor.y * target_spacing.1,
        Plane::Sagittal => cursor.x * target_spacing.2,
    };

    let row_vec = scale3(
        [
            native_lattice.image_orientation[0],
            native_lattice.image_orientation[1],
            native_lattice.image_orientation[2],
        ],
        native_lattice.pixel_spacing.0,
    );
    let col_vec = scale3(
        [
            native_lattice.image_orientation[3],
            native_lattice.image_orientation[4],
            native_lattice.image_orientation[5],
        ],
        native_lattice.pixel_spacing.1,
    );
    let normal = normalize3(cross3(
        [
            native_lattice.image_orientation[0],
            native_lattice.image_orientation[1],
            native_lattice.image_orientation[2],
        ],
        [
            native_lattice.image_orientation[3],
            native_lattice.image_orientation[4],
            native_lattice.image_orientation[5],
        ],
    ));
    let slice_vec = scale3(normal, native_lattice.slice_spacing);

    let (u_step, v_step) = oblique_plane_steps(row_vec, col_vec, slice_vec, plane)?;
    let mut polygons: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut min_u = f32::INFINITY;
    let mut min_v = f32::INFINITY;
    let mut max_u = f32::NEG_INFINITY;
    let mut max_v = f32::NEG_INFINITY;

    for slice in 0..shape.slices {
        for row in 0..shape.rows {
            for col in 0..shape.cols {
                let native_idx = slice * shape.rows * shape.cols + row * shape.cols + col;
                if occupancy.filled_cells[native_idx] == 0 {
                    continue;
                }

                let voxel_origin = add3(
                    add3(
                        add3(
                            native_lattice.image_position,
                            scale3(row_vec, (shape.row_start + row as i32) as f32),
                        ),
                        scale3(col_vec, (shape.col_start + col as i32) as f32),
                    ),
                    scale3(slice_vec, (shape.slice_start + slice as i32) as f32),
                );

                let corners = voxel_corners(voxel_origin, row_vec, col_vec, slice_vec);
                let polygon = intersect_voxel_with_view_plane(&corners, plane, plane_mm);
                if polygon.len() < 3 {
                    continue;
                }
                for point in &polygon {
                    min_u = min_u.min(point[0]);
                    min_v = min_v.min(point[1]);
                    max_u = max_u.max(point[0]);
                    max_v = max_v.max(point[1]);
                }
                polygons.push(polygon);
            }
        }
    }

    if polygons.is_empty() || !min_u.is_finite() || !min_v.is_finite() || !max_u.is_finite() || !max_v.is_finite() {
        return Some(Vec::new());
    }

    let width = (((max_u - min_u) / u_step).ceil().max(0.0) as usize).saturating_add(1);
    let height = (((max_v - min_v) / v_step).ceil().max(0.0) as usize).saturating_add(1);
    if width == 0 || height == 0 {
        return Some(Vec::new());
    }

    let mut plane_mask = vec![0u8; width * height];
    for polygon_mm in polygons {
        let polygon_uv: Vec<(f32, f32)> = polygon_mm
            .iter()
            .map(|point| ((point[0] - min_u) / u_step, (point[1] - min_v) / v_step))
            .collect();
        let ((u0, u1), (v0, v1)) = polygon_bounds_i32(&polygon_uv);
        for vv in v0..=v1 {
            for uu in u0..=u1 {
                if uu < 0 || vv < 0 {
                    continue;
                }
                let (u_idx, v_idx) = (uu as usize, vv as usize);
                if u_idx >= width || v_idx >= height {
                    continue;
                }
                if polygon_covers_cell(uu as f32, vv as f32, &polygon_uv) {
                    plane_mask[v_idx * width + u_idx] = 1;
                }
            }
        }
    }

    Some(extract_boundary_segments_from_plane_mask(
        &plane_mask,
        width,
        height,
        u_step,
        v_step,
        min_u,
        min_v,
    ))
}

fn oblique_plane_steps(
    row_vec: [f32; 3],
    col_vec: [f32; 3],
    slice_vec: [f32; 3],
    plane: Plane,
) -> Option<(f32, f32)> {
    let projected = [
        project_vector_to_view_plane(row_vec, plane),
        project_vector_to_view_plane(col_vec, plane),
        project_vector_to_view_plane(slice_vec, plane),
    ];

    let mut u_step = f32::INFINITY;
    let mut v_step = f32::INFINITY;
    for [u, v] in projected {
        if u.abs() > 1e-4 {
            u_step = u_step.min(u.abs());
        }
        if v.abs() > 1e-4 {
            v_step = v_step.min(v.abs());
        }
    }
    if !u_step.is_finite() || !v_step.is_finite() {
        return None;
    }
    Some((u_step, v_step))
}

fn voxel_corners(
    origin: [f32; 3],
    row_vec: [f32; 3],
    col_vec: [f32; 3],
    slice_vec: [f32; 3],
) -> [[f32; 3]; 8] {
    let rc = add3(row_vec, col_vec);
    let rs = add3(row_vec, slice_vec);
    let cs = add3(col_vec, slice_vec);
    let rcs = add3(rc, slice_vec);
    [
        origin,
        add3(origin, row_vec),
        add3(origin, col_vec),
        add3(origin, rc),
        add3(origin, slice_vec),
        add3(origin, rs),
        add3(origin, cs),
        add3(origin, rcs),
    ]
}

fn intersect_voxel_with_view_plane(
    corners: &[[f32; 3]; 8],
    plane: Plane,
    plane_mm: f32,
) -> Vec<[f32; 2]> {
    const EDGES: [(usize, usize); 12] = [
        (0, 1), (0, 2), (0, 4),
        (1, 3), (1, 5),
        (2, 3), (2, 6),
        (3, 7),
        (4, 5), (4, 6),
        (5, 7),
        (6, 7),
    ];
    let axis = match plane {
        Plane::Axial => 2,
        Plane::Coronal => 1,
        Plane::Sagittal => 0,
    };
    let mut points = Vec::new();
    for (a_idx, b_idx) in EDGES {
        let a = corners[a_idx];
        let b = corners[b_idx];
        let da = a[axis] - plane_mm;
        let db = b[axis] - plane_mm;
        if da.abs() <= 1e-4 && db.abs() <= 1e-4 {
            push_unique_plane_point(&mut points, project_point_to_view_plane(a, plane));
            push_unique_plane_point(&mut points, project_point_to_view_plane(b, plane));
            continue;
        }
        if da.abs() <= 1e-4 {
            push_unique_plane_point(&mut points, project_point_to_view_plane(a, plane));
            continue;
        }
        if db.abs() <= 1e-4 {
            push_unique_plane_point(&mut points, project_point_to_view_plane(b, plane));
            continue;
        }
        if da * db > 0.0 {
            continue;
        }
        let t = da / (da - db);
        let intersection = [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
        ];
        push_unique_plane_point(&mut points, project_point_to_view_plane(intersection, plane));
    }
    sort_polygon_points(&mut points);
    points
}

fn project_point_to_view_plane(point: [f32; 3], plane: Plane) -> [f32; 2] {
    match plane {
        Plane::Axial => [point[0], point[1]],
        Plane::Coronal => [point[0], point[2]],
        Plane::Sagittal => [point[1], point[2]],
    }
}

fn project_vector_to_view_plane(vector: [f32; 3], plane: Plane) -> [f32; 2] {
    match plane {
        Plane::Axial => [vector[0], vector[1]],
        Plane::Coronal => [vector[0], vector[2]],
        Plane::Sagittal => [vector[1], vector[2]],
    }
}

fn push_unique_plane_point(points: &mut Vec<[f32; 2]>, point: [f32; 2]) {
    if points.iter().any(|existing| {
        (existing[0] - point[0]).abs() <= 1e-4 && (existing[1] - point[1]).abs() <= 1e-4
    }) {
        return;
    }
    points.push(point);
}

fn sort_polygon_points(points: &mut Vec<[f32; 2]>) {
    if points.len() < 3 {
        return;
    }
    let center = points.iter().fold([0.0f32, 0.0f32], |mut acc, point| {
        acc[0] += point[0];
        acc[1] += point[1];
        acc
    });
    let inv_len = 1.0 / points.len() as f32;
    let centroid = [center[0] * inv_len, center[1] * inv_len];
    points.sort_by(|a, b| {
        let angle_a = (a[1] - centroid[1]).atan2(a[0] - centroid[0]);
        let angle_b = (b[1] - centroid[1]).atan2(b[0] - centroid[0]);
        angle_a.partial_cmp(&angle_b).unwrap_or(std::cmp::Ordering::Equal)
    });
}

fn extract_boundary_segments_from_plane_mask(
    plane_mask: &[u8],
    width: usize,
    height: usize,
    u_step: f32,
    v_step: f32,
    u_origin: f32,
    v_origin: f32,
) -> Vec<([f32; 2], [f32; 2])> {
    let mut segments = Vec::new();

    let is_set = |row: isize, col: isize| -> bool {
        if row < 0 || col < 0 {
            return false;
        }
        let (row_u, col_u) = (row as usize, col as usize);
        if row_u >= height || col_u >= width {
            return false;
        }
        plane_mask[row_u * width + col_u] != 0
    };

    for row in 0..height {
        for col in 0..width {
            if plane_mask[row * width + col] == 0 {
                continue;
            }
            let um = u_origin + col as f32 * u_step + u_step * 0.5;
            let vm = v_origin + row as f32 * v_step + v_step * 0.5;
            let row_i = row as isize;
            let col_i = col as isize;
            let u0 = um - u_step * 0.5;
            let u1 = um + u_step * 0.5;
            let v0 = vm - v_step * 0.5;
            let v1 = vm + v_step * 0.5;
            if !is_set(row_i - 1, col_i) { segments.push(([u0, v0], [u1, v0])); }
            if !is_set(row_i + 1, col_i) { segments.push(([u0, v1], [u1, v1])); }
            if !is_set(row_i, col_i - 1) { segments.push(([u0, v0], [u0, v1])); }
            if !is_set(row_i, col_i + 1) { segments.push(([u1, v0], [u1, v1])); }
        }
    }

    segments
}

fn estimate_structure_voxel_volume(structure: &RtStructure, (dz, dy, dx): (f32, f32, f32)) -> usize {
    if dz <= 0.0 || dy <= 0.0 || dx <= 0.0 {
        return 0;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut max_z = f32::NEG_INFINITY;

    for contour in &structure.contours {
        for point in contour {
            min_x = min_x.min(point[0]);
            min_y = min_y.min(point[1]);
            min_z = min_z.min(point[2]);
            max_x = max_x.max(point[0]);
            max_y = max_y.max(point[1]);
            max_z = max_z.max(point[2]);
        }
    }

    if !min_x.is_finite() || !min_y.is_finite() || !min_z.is_finite()
        || !max_x.is_finite() || !max_y.is_finite() || !max_z.is_finite()
    {
        return 0;
    }

    let sx = ((max_x - min_x) / dx).abs().ceil().max(1.0) as usize;
    let sy = ((max_y - min_y) / dy).abs().ceil().max(1.0) as usize;
    let sz = ((max_z - min_z) / dz).abs().ceil().max(1.0) as usize;
    sx.saturating_mul(sy).saturating_mul(sz)
}

fn structure_z_range_mm(structure: &RtStructure) -> Option<(f32, f32)> {
    let mut z_min = f32::INFINITY;
    let mut z_max = f32::NEG_INFINITY;
    for contour in &structure.contours {
        for p in contour {
            z_min = z_min.min(p[2]);
            z_max = z_max.max(p[2]);
        }
    }
    if z_min.is_finite() && z_max.is_finite() {
        Some((z_min, z_max))
    } else {
        None
    }
}

fn point_in_polygon(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > py) != (yj > py) {
            let denom = (yj - yi).abs().max(1e-6);
            let x_int = (xj - xi) * (py - yi) / denom + xi;
            if px < x_int { inside = !inside; }
        }
        j = i;
    }
    inside
}

fn polygon_covers_cell(cell_u: f32, cell_v: f32, poly: &[(f32, f32)]) -> bool {
    const SAMPLE_POINTS: [(f32, f32); 9] = [
        (0.5, 0.5),
        (0.0, 0.0),
        (1.0, 0.0),
        (0.0, 1.0),
        (1.0, 1.0),
        (0.5, 0.0),
        (0.0, 0.5),
        (1.0, 0.5),
        (0.5, 1.0),
    ];

    SAMPLE_POINTS.iter().any(|(du, dv)| {
        point_in_polygon(cell_u + du, cell_v + dv, poly)
    }) || polygon_intersects_cell_edges(cell_u, cell_v, poly)
}

fn polygon_intersects_cell_edges(cell_u: f32, cell_v: f32, poly: &[(f32, f32)]) -> bool {
    let cell_edges = [
        ((cell_u, cell_v), (cell_u + 1.0, cell_v)),
        ((cell_u + 1.0, cell_v), (cell_u + 1.0, cell_v + 1.0)),
        ((cell_u + 1.0, cell_v + 1.0), (cell_u, cell_v + 1.0)),
        ((cell_u, cell_v + 1.0), (cell_u, cell_v)),
    ];

    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        for (edge_start, edge_end) in cell_edges {
            if line_segments_intersect(a, b, edge_start, edge_end) {
                return true;
            }
        }
    }

    false
}

fn line_segments_intersect(
    a0: (f32, f32),
    a1: (f32, f32),
    b0: (f32, f32),
    b1: (f32, f32),
) -> bool {
    fn orient(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
        (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
    }

    fn on_segment(a: (f32, f32), b: (f32, f32), p: (f32, f32)) -> bool {
        let min_x = a.0.min(b.0) - 1e-4;
        let max_x = a.0.max(b.0) + 1e-4;
        let min_y = a.1.min(b.1) - 1e-4;
        let max_y = a.1.max(b.1) + 1e-4;
        p.0 >= min_x && p.0 <= max_x && p.1 >= min_y && p.1 <= max_y
    }

    let o1 = orient(a0, a1, b0);
    let o2 = orient(a0, a1, b1);
    let o3 = orient(b0, b1, a0);
    let o4 = orient(b0, b1, a1);

    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return true;
    }

    (o1.abs() <= 1e-4 && on_segment(a0, a1, b0))
        || (o2.abs() <= 1e-4 && on_segment(a0, a1, b1))
        || (o3.abs() <= 1e-4 && on_segment(b0, b1, a0))
        || (o4.abs() <= 1e-4 && on_segment(b0, b1, a1))
}

fn is_identity_axial_iop(iop: [f32; 6]) -> bool {
    const EPS: f32 = 1e-4;
    (iop[0] - 1.0).abs() <= EPS
        && iop[1].abs() <= EPS
        && iop[2].abs() <= EPS
        && iop[3].abs() <= EPS
        && (iop[4] - 1.0).abs() <= EPS
        && iop[5].abs() <= EPS
}

#[inline] fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0]*b[0] + a[1]*b[1] + a[2]*b[2]
}
#[inline] fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[inline] fn scale3(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}
#[inline] fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0]]
}
#[inline] fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let n2 = dot3(v, v);
    if n2 <= 1e-12 { return [0.0, 0.0, 0.0]; }
    let inv = n2.sqrt().recip();
    [v[0]*inv, v[1]*inv, v[2]*inv]
}
