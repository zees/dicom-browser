use egui::{
    Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};

use std::sync::{mpsc, Arc};

use crate::model::{
    frame_to_color_image, Cursor3D, ImageVolume, OverlayLayer, RawFrame, RtStructure,
};

mod geometry;
mod types;
mod slice_extraction;
mod structure_cache;

use types::{
    Plane, ViewportState, StructureMaskCache, StructureBuildMsg,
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

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A point marker placed by the user via double-click.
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

        let axial_rect    = Rect::from_min_size(avail.min,                             Vec2::new(half_w, half_h));
        let coronal_rect  = Rect::from_min_size(avail.min + Vec2::new(half_w, 0.0),    Vec2::new(half_w, half_h));
        let sagittal_rect = Rect::from_min_size(avail.min + Vec2::new(0.0,    half_h), Vec2::new(half_w, half_h));
        let info_rect     = Rect::from_min_size(avail.min + Vec2::new(half_w, half_h), Vec2::new(half_w, half_h));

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

        let vp_rects = [
            Rect::from_min_size(avail.min,                                    Vec2::new(half_w, half_h)), // [0] Axial    top-left
            Rect::from_min_size(avail.min + Vec2::new(half_w, 0.0),           Vec2::new(half_w, half_h)), // [1] Coronal  top-right
            Rect::from_min_size(avail.min + Vec2::new(0.0,    half_h),        Vec2::new(half_w, half_h)), // [2] Sagittal bottom-left
        ];
        let info_rect = Rect::from_min_size(
            avail.min + Vec2::new(half_w, half_h),
            Vec2::new(half_w, half_h),
        );

        ui.allocate_rect(avail, Sense::hover());

        // ── Async texture refresh ─────────────────────────────────────────────
        {
            const NAMES: [&str; 3] = ["mpr_axial", "mpr_coronal", "mpr_sagittal"];
            let ctx    = ui.ctx().clone();
            let cursor = self.cursor;
            let wc     = self.window_center;
            let ww     = self.window_width;

            let vol_arc = self.volume.as_ref().map(Arc::clone);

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
            let gap        = 8.0_f32;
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
                                self.cursor.z = (self.cursor.z + delta.y / (dz * scale))
                                    .clamp(0.0, nz.saturating_sub(1) as f32);
                                dirty_sagittal = true;
                                dirty_axial    = true;
                            }
                            Plane::Sagittal => {
                                self.cursor.y = (self.cursor.y - delta.x / (dy * scale))
                                    .clamp(0.0, ny.saturating_sub(1) as f32);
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
                                    let p_iop = self.iop.unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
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

            // ── Dose wash controls ────────────────────────────────────────────
            if !self.overlays.is_empty() {
                child.separator();
                let dose_dirty = egui::CollapsingHeader::new(
                    RichText::new("Dose wash").small().color(Color32::from_gray(180))
                )
                .default_open(true)
                .show(&mut child, |ui| -> bool {
                    let mut dirty = false;
                    if let Some(ov) = self.overlays.iter_mut().find(|o| o.visible) {
                        let max_gy = ov.display_range.1;

                        // Min dose field.
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Min dose").small());
                            if ui.add(
                                egui::DragValue::new(&mut ov.display_range.0)
                                    .speed(0.1)
                                    .suffix(" Gy")
                                    .range(0.0..=max_gy),
                            ).changed() {
                                dirty = true;
                            }
                        });

                        // Colour-stop table (reversed: highest dose first).
                        egui::Grid::new("dose_stops_grid")
                            .num_columns(2)
                            .spacing([6.0, 2.0])
                            .striped(true)
                            .show(ui, |ui| {
                                ui.label(RichText::new("Dose (Gy)").small().color(Color32::from_gray(110)));
                                ui.label(RichText::new("Colour").small().color(Color32::from_gray(110)));
                                ui.end_row();

                                for stop in ov.dose_stops.iter_mut().rev() {
                                    if ui.add(
                                        egui::DragValue::new(&mut stop.dose_gy)
                                            .speed(0.1)
                                            .suffix(" Gy")
                                            .range(0.0..=max_gy),
                                    ).changed() {
                                        dirty = true;
                                    }
                                    if egui::color_picker::color_edit_button_srgba(
                                        ui,
                                        &mut stop.color,
                                        egui::color_picker::Alpha::Opaque,
                                    ).changed() {
                                        dirty = true;
                                    }
                                    ui.end_row();
                                }
                            });
                    }
                    dirty
                })
                .body_returned
                .unwrap_or(false);
                if dose_dirty {
                    dirty_axial = true; dirty_coronal = true; dirty_sagittal = true;
                }
            }

            // ── Registration overlay controls ─────────────────────────────────
            if self.reg_secondary.is_some() {
                let mut dirty_overlay = false;
                child.separator();
                child.label(RichText::new("Registration overlay").small().color(Color32::from_gray(180)));

                const BLUE_COL:  Color32 = Color32::from_rgb(0,   90, 255);
                const AMBER_COL: Color32 = Color32::from_rgb(255, 191,   0);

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

            // ── X / Y / Z coordinates ─────────────────────────────────────────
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

                let show_dose_col = self.markers.iter().any(|m| m.dose_gy.is_some());
                let ncols = if show_dose_col { 6 } else { 5 };

                egui::Grid::new("marker_header")
                    .num_columns(ncols)
                    .spacing([4.0, 2.0])
                    .show(&mut child, |ui| {
                        for h in ["X mm", "Y mm", "Z mm", "HU"] {
                            ui.label(RichText::new(h).color(Color32::from_gray(120)).small());
                        }
                        if show_dose_col {
                            ui.label(RichText::new("Gy").color(Color32::from_gray(120)).small());
                        }
                        ui.label(RichText::new("").small());
                        ui.end_row();
                    });

                let marker_data: Vec<(f32, f32, f32, f32, Option<f32>)> = self.markers.iter()
                    .map(|m| (m.x_mm, m.y_mm, m.z_mm, m.hu, m.dose_gy))
                    .collect();

                let avail_h = child.available_rect_before_wrap().height();
                let mut to_delete: Option<usize> = None;
                let mut to_jump:   Option<usize> = None;
                egui::ScrollArea::vertical()
                    .max_height(avail_h)
                    .id_salt("markers_scroll")
                    .show(&mut child, |ui| {
                        egui::Grid::new("marker_rows")
                            .num_columns(ncols)
                            .spacing([4.0, 2.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for (i, (x, y, z, hu, dose)) in marker_data.iter().enumerate() {
                                    let r = [
                                        ui.add(egui::Label::new(RichText::new(format!("{x:.1}")).small()).sense(Sense::click())),
                                        ui.add(egui::Label::new(RichText::new(format!("{y:.1}")).small()).sense(Sense::click())),
                                        ui.add(egui::Label::new(RichText::new(format!("{z:.1}")).small()).sense(Sense::click())),
                                        ui.add(egui::Label::new(RichText::new(format!("{hu:.0}")).small()).sense(Sense::click())),
                                    ];
                                    if show_dose_col {
                                        let dose_text = match dose {
                                            Some(d) => format!("{d:.3}"),
                                            None    => "—".to_owned(),
                                        };
                                        ui.label(RichText::new(dose_text).small());
                                    }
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
                        let (x, y, z, _, _) = marker_data[i];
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

/// Format a DICOM DS patient name (e.g. `"SMITH^JOHN^A"`) for display.
/// Replaces `^` separators with spaces and trims trailing whitespace.
fn format_patient_name(raw: &str) -> String {
    let formatted = raw.replace('^', " ");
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
