use egui::{
    Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};

use std::sync::{mpsc, Arc};
use std::sync::atomic::{AtomicUsize, Ordering};
use rayon::prelude::*;

use crate::volume::{
    frame_to_color_image, windowing::hu_slice_to_color_image, Cursor3D, ImageVolume,
    OverlayLayer, RawFrame, RtStructure, SourcePixelPlanesCharacteristics,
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
    per_structure: Vec<Option<StructureSliceCache>>,
}

#[derive(Clone)]
struct StructureSliceCache {
    /// Per axial slice index: boundary segments in (x_mm, y_mm).
    axial_segments:   Vec<Vec<([f32; 2], [f32; 2])>>,
    /// Per coronal slice index: boundary segments in (x_mm, z_mm).
    coronal_segments: Vec<Vec<([f32; 2], [f32; 2])>>,
    /// Per sagittal slice index: boundary segments in (y_mm, z_mm).
    sagittal_segments: Vec<Vec<([f32; 2], [f32; 2])>>,
    voxel_mm3: Option<f32>,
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
        cache: StructureSliceCache,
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

    pub fn set_structures(&mut self, structures: Vec<RtStructure>) {
        self.structures = structures;
        for (i, s) in self.structures.iter().enumerate() {
            let (z_min, z_max) = structure_z_range_mm(s).unwrap_or((0.0, 0.0));
            eprintln!(
                "RTSTRUCT DBG: ROI[{i}] '{}' contours={} z_range_mm=[{z_min:.3},{z_max:.3}] source_iop={:?} source_dz={:?}",
                s.name,
                s.contours.len(),
                s.source_planes.as_ref().and_then(|sp| sp.image_orientation),
                s.source_planes.as_ref().and_then(|sp| sp.slice_spacing),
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
                        let (tx, rx)  = mpsc::channel();
                        vp.pending    = Some(rx);
                        vp.dirty      = false;
                        let plane     = vp.plane;
                        let ctx2      = ctx.clone();
                        rayon::spawn(move || {
                            let img = extract_slice_image(&vol, cursor, plane, wc, ww);
                            // If the receiver was dropped (viewport invalidated again
                            // before we finished), the send is silently ignored.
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

/// Extract the appropriate 2-D slice from the volume and apply W/L windowing.
fn extract_slice_image(
    vol: &ImageVolume,
    cursor: Cursor3D,
    plane: Plane,
    wc: f64,
    ww: f64,
) -> egui::ColorImage {
    match plane {
        Plane::Axial => {
            let slice = vol.axial_slice(cursor.axial_index());
            let rows  = slice.shape()[0];
            let cols  = slice.shape()[1];
            // axial_slice returns a contiguous ArrayView2 — as_slice() is always Some.
            hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
        }
        Plane::Coronal => {
            let slice = vol.coronal_slice(cursor.coronal_index());
            let rows  = slice.shape()[0]; // n_slices
            let cols  = slice.shape()[1]; // n_cols (X)
            hu_slice_to_color_image(slice.as_slice().unwrap_or(&[]), rows, cols, wc, ww)
        }
        Plane::Sagittal => {
            let slice = vol.sagittal_slice(cursor.sagittal_index());
            let rows  = slice.shape()[0]; // n_slices
            let cols  = slice.shape()[1]; // n_rows (Y)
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
            if let Some(slice_cache) = cache.per_structure.get(si).and_then(|c| c.as_ref()) {
                draw_cached_boundary(
                    painter,
                    slice_cache,
                    plane,
                    cursor,
                    origin,
                    scale,
                    v_flip,
                    phys_h,
                    structure.color,
                );
                continue;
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
                    StructureBuildMsg::RoiReady { generation, index, cache }
                        if generation == self.structure_build_generation =>
                    {
                        if self.structure_volume_mm3.len() <= index {
                            self.structure_volume_mm3.resize(index + 1, None);
                        }
                        if let Some(global_cache) = self.structure_masks.as_mut() {
                            self.structure_volume_mm3[index] = cache.voxel_mm3;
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

                // ── Determine native grid for this ROI ───────────────────
                // For HDSS (SPPC present and complete), use the source-plane
                // spacing for the slice direction; keep dx/dy from CT.
                // For BRTO (no SPPC), use CT spacing throughout.
                //
                // The mask is always indexed in CT grid (nz × ny × nx) with
                // CT spacing.  Each contour's filled pixels are converted back
                // to patient-XYZ and mapped to the CT grid cell.
                let raster_dz = structure
                    .source_planes
                    .as_ref()
                    .and_then(|sp| sp.slice_spacing)
                    .filter(|&v| v > 0.0)
                    .unwrap_or(dz);

                let raster_dx = structure
                    .source_planes
                    .as_ref()
                    .and_then(|sp| sp.pixel_spacing)
                    .map(|(_, cd)| cd)
                    .filter(|&v| v > 0.0)
                    .unwrap_or(dx);

                let raster_dy = structure
                    .source_planes
                    .as_ref()
                    .and_then(|sp| sp.pixel_spacing)
                    .map(|(rd, _)| rd)
                    .filter(|&v| v > 0.0)
                    .unwrap_or(dy);

                // ── Build mask in CT-grid coords ─────────────────────────
                let mut mask = vec![0u8; nz * ny * nx];
                let mut voxel_count = 0usize;

                for contour in &structure.contours {
                    if contour.len() < 3 {
                        continue;
                    }
                    rasterize_contour_into_ct_mask(
                        &mut mask,
                        &mut voxel_count,
                        (nz, ny, nx),
                        (dz, dy, dx),
                        contour,
                        structure.source_planes.as_ref(),
                        (raster_dz, raster_dy, raster_dx),
                    );
                }

                // ── Extract boundary segments in patient-XYZ ────────────
                let mut axial_segs:   Vec<Vec<([f32; 2], [f32; 2])>> = vec![Vec::new(); nz];
                let mut coronal_segs: Vec<Vec<([f32; 2], [f32; 2])>> = vec![Vec::new(); ny];
                let mut sagittal_segs: Vec<Vec<([f32; 2], [f32; 2])>> = vec![Vec::new(); nx];

                for z in 0..nz {
                    for y in 0..ny {
                        for x in 0..nx {
                            if mask[z * ny * nx + y * nx + x] == 0 {
                                continue;
                            }
                            // Patient-space mm coordinates for voxel centre
                            let xm = x as f32 * dx + dx * 0.5;
                            let ym = y as f32 * dy + dy * 0.5;
                            let zm = z as f32 * dz + dz * 0.5;

                            let set = |iz: isize, iy: isize, ix: isize| -> bool {
                                if ix < 0 || iy < 0 || iz < 0 { return false; }
                                let (zu, yu, xu) = (iz as usize, iy as usize, ix as usize);
                                if zu >= nz || yu >= ny || xu >= nx { return false; }
                                mask[zu * ny * nx + yu * nx + xu] != 0
                            };

                            let zi = z as isize;
                            let yi = y as isize;
                            let xi = x as isize;

                            // ── Axial (XY plane, indexed by z) ──────────
                            {
                                let top    = !set(zi - 1, yi, xi);
                                let bot    = !set(zi + 1, yi, xi);
                                let left_  = !set(zi, yi, xi - 1);
                                let right_ = !set(zi, yi, xi + 1);
                                let front  = !set(zi, yi - 1, xi);
                                let back   = !set(zi, yi + 1, xi);
                                let segs = &mut axial_segs[z];
                                let x0 = xm - dx * 0.5; let x1 = xm + dx * 0.5;
                                let y0 = ym - dy * 0.5; let y1 = ym + dy * 0.5;
                                if front  { segs.push(([x0, y0], [x1, y0])); }
                                if back   { segs.push(([x0, y1], [x1, y1])); }
                                if left_  { segs.push(([x0, y0], [x0, y1])); }
                                if right_ { segs.push(([x1, y0], [x1, y1])); }
                                let _ = top; let _ = bot;
                            }

                            // ── Coronal (XZ plane, indexed by y) ────────
                            {
                                let left_  = !set(zi, yi, xi - 1);
                                let right_ = !set(zi, yi, xi + 1);
                                let top    = !set(zi - 1, yi, xi);
                                let bot    = !set(zi + 1, yi, xi);
                                let front  = !set(zi, yi - 1, xi);
                                let back   = !set(zi, yi + 1, xi);
                                let segs = &mut coronal_segs[y];
                                let x0 = xm - dx * 0.5; let x1 = xm + dx * 0.5;
                                let z0 = zm - dz * 0.5; let z1 = zm + dz * 0.5;
                                if top    { segs.push(([x0, z0], [x1, z0])); }
                                if bot    { segs.push(([x0, z1], [x1, z1])); }
                                if left_  { segs.push(([x0, z0], [x0, z1])); }
                                if right_ { segs.push(([x1, z0], [x1, z1])); }
                                let _ = front; let _ = back;
                            }

                            // ── Sagittal (YZ plane, indexed by x) ───────
                            {
                                let left_  = !set(zi, yi - 1, xi);
                                let right_ = !set(zi, yi + 1, xi);
                                let top    = !set(zi - 1, yi, xi);
                                let bot    = !set(zi + 1, yi, xi);
                                let front  = !set(zi, yi, xi - 1);
                                let back   = !set(zi, yi, xi + 1);
                                let segs = &mut sagittal_segs[x];
                                let y0 = ym - dy * 0.5; let y1 = ym + dy * 0.5;
                                let z0 = zm - dz * 0.5; let z1 = zm + dz * 0.5;
                                if top    { segs.push(([y0, z0], [y1, z0])); }
                                if bot    { segs.push(([y0, z1], [y1, z1])); }
                                if left_  { segs.push(([y0, z0], [y0, z1])); }
                                if right_ { segs.push(([y1, z0], [y1, z1])); }
                                let _ = front; let _ = back;
                            }
                        }
                    }
                }

                let voxel_mm3 = voxel_count as f32 * dx * dy * dz;

                let slice_cache = StructureSliceCache {
                    axial_segments: axial_segs,
                    coronal_segments: coronal_segs,
                    sagittal_segments: sagittal_segs,
                    voxel_mm3: Some(voxel_mm3),
                };

                let _ = tx_local.send(StructureBuildMsg::RoiReady {
                    generation,
                    index: idx,
                    cache: slice_cache,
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

/// Rasterize one CLOSED_PLANAR contour into the CT-grid mask.
///
/// Strategy (unified for BRTO and HDSS):
/// 1. Determine the plane's IOP and IPP:
///    - HDSS: from SPPC.
///    - BRTO: IOP is axial (Z-slices), IPP is the contour average projected to Z.
/// 2. Project contour points into the 2-D plane frame (u/v pixel coords).
/// 3. Rasterize the 2-D polygon.
/// 4. For each filled pixel, compute patient-XYZ mm and map to CT grid.
fn rasterize_contour_into_ct_mask(
    mask: &mut [u8],
    voxel_count: &mut usize,
    (nz, ny, nx): (usize, usize, usize),
    (dz, dy, dx): (f32, f32, f32),
    contour: &[[f32; 3]],
    source_planes: Option<&SourcePixelPlanesCharacteristics>,
    (raster_dz, raster_dy, raster_dx): (f32, f32, f32),
) {
    // ── Obtain plane orientation ─────────────────────────────────────────
    let (iop, ipp, ps_row, ps_col, _slice_dz) = if let Some(sp) = source_planes {
        let iop = match sp.image_orientation { Some(v) => v, None => return };
        let ipp = match sp.image_position   { Some(v) => v, None => return };
        let (row_sp, col_sp) = match sp.pixel_spacing { Some(v) => v, None => return };
        let slice_dz = sp.slice_spacing.unwrap_or(raster_dz);
        (iop, ipp, row_sp, col_sp, slice_dz)
    } else {
        // BRTO: axial orientation (X→row, Y→col), IPP from mean Z of contour.
        let iop: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let avg_z = contour.iter().map(|p| p[2]).sum::<f32>() / contour.len() as f32;
        let ipp = [0.0f32, 0.0, avg_z];
        (iop, ipp, raster_dy, raster_dx, raster_dz)
    };

    let row_dir = normalize3([iop[0], iop[1], iop[2]]);
    let col_dir = normalize3([iop[3], iop[4], iop[5]]);
    let normal  = normalize3(cross3(row_dir, col_dir));

    // ── Project contour to 2-D (col=u, row=v) pixel coords ──────────────
    let mut poly_uv: Vec<(f32, f32)> = Vec::with_capacity(contour.len());
    for p in contour {
        let d = [p[0] - ipp[0], p[1] - ipp[1], p[2] - ipp[2]];
        let u = dot3(d, col_dir) / ps_col;
        let v = dot3(d, row_dir) / ps_row;
        poly_uv.push((u, v));
    }

    if poly_uv.len() < 3 {
        return;
    }

    // ── Bounding box in pixel coords ────────────────────────────────────
    let (mut min_u, mut max_u, mut min_v, mut max_v) =
        (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY);
    for (u, v) in &poly_uv {
        min_u = min_u.min(*u); max_u = max_u.max(*u);
        min_v = min_v.min(*v); max_v = max_v.max(*v);
    }

    let u0 = min_u.floor() as isize;
    let u1 = max_u.ceil()  as isize;
    let v0 = min_v.floor() as isize;
    let v1 = max_v.ceil()  as isize;

    for vv in v0..=v1 {
        for uu in u0..=u1 {
            if !point_in_polygon(uu as f32 + 0.5, vv as f32 + 0.5, &poly_uv) {
                continue;
            }
            // Patient-XYZ mm for this SPPC pixel centre:
            let px = ipp[0] + col_dir[0] * ((uu as f32 + 0.5) * ps_col)
                            + row_dir[0] * ((vv as f32 + 0.5) * ps_row)
                            + normal[0] * 0.0; // on-plane
            let py = ipp[1] + col_dir[1] * ((uu as f32 + 0.5) * ps_col)
                            + row_dir[1] * ((vv as f32 + 0.5) * ps_row)
                            + normal[1] * 0.0;
            let pz = ipp[2] + col_dir[2] * ((uu as f32 + 0.5) * ps_col)
                            + row_dir[2] * ((vv as f32 + 0.5) * ps_row)
                            + normal[2] * 0.0;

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
}

fn draw_cached_boundary(
    painter: &egui::Painter,
    cache: &StructureSliceCache,
    plane: Plane,
    cursor: Cursor3D,
    origin: Pos2,
    scale: f32,
    v_flip: bool,
    phys_h: f32,
    color: Color32,
) {
    let stroke = Stroke::new(1.25, color);
    let segments = match plane {
        Plane::Axial    => cache.axial_segments.get(cursor.axial_index())
            .map(|s| s.as_slice()).unwrap_or(&[]),
        Plane::Coronal  => cache.coronal_segments.get(cursor.coronal_index())
            .map(|s| s.as_slice()).unwrap_or(&[]),
        Plane::Sagittal => cache.sagittal_segments.get(cursor.sagittal_index())
            .map(|s| s.as_slice()).unwrap_or(&[]),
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
    if z_min.is_finite() && z_max.is_finite() { Some((z_min, z_max)) } else { None }
}

fn estimate_structure_voxel_volume(structure: &RtStructure, (dz, dy, dx): (f32, f32, f32)) -> usize {
    if structure.contours.is_empty() || dx <= 0.0 || dy <= 0.0 || dz <= 0.0 { return 0; }
    let mut min_x = f32::INFINITY; let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY; let mut max_y = f32::NEG_INFINITY;
    let mut min_z = f32::INFINITY; let mut max_z = f32::NEG_INFINITY;
    for contour in &structure.contours {
        for p in contour {
            min_x = min_x.min(p[0]); max_x = max_x.max(p[0]);
            min_y = min_y.min(p[1]); max_y = max_y.max(p[1]);
            min_z = min_z.min(p[2]); max_z = max_z.max(p[2]);
        }
    }
    if !min_x.is_finite() || !min_y.is_finite() || !min_z.is_finite() { return 0; }
    let sx = ((max_x - min_x) / dx).abs().ceil().max(1.0) as usize;
    let sy = ((max_y - min_y) / dy).abs().ceil().max(1.0) as usize;
    let sz = ((max_z - min_z) / dz).abs().ceil().max(1.0) as usize;
    sx.saturating_mul(sy).saturating_mul(sz)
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

#[inline] fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0]*b[0] + a[1]*b[1] + a[2]*b[2]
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
