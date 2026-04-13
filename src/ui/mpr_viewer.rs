use egui::{
    Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};

use std::sync::{mpsc, Arc};

use crate::volume::{
    frame_to_color_image, windowing::hu_slice_to_color_image, Cursor3D, ImageVolume,
    OverlayLayer, RawFrame, RtStructure,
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
        for vp in &mut self.viewports {
            vp.reset();
        }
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
            if let Some((nz, ny, nx)) = vol_dims {
                let (dz, dy, dx) = spacing;
                let (phys_w, phys_h) = plane_phys_size(plane, nz, ny, nx, spacing);
                if phys_w > 0.0 && phys_h > 0.0 {
                    let scale  = fit_scale_phys(phys_w, phys_h, rect) * self.zoom;
                    let v_flip = matches!(plane, Plane::Coronal | Plane::Sagittal);
                    let (pu_mm, pv_mm_raw) = in_plane_cursor_mm(self.cursor, plane, spacing);
                    let pv_mm = if v_flip { phys_h - pv_mm_raw } else { pv_mm_raw };
                    let origin = rect.center() - Vec2::new(pu_mm * scale, pv_mm * scale);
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
                        let (phys_w, phys_h) = plane_phys_size(plane, nz, ny, nx, spacing);
                        let scale = fit_scale_phys(phys_w, phys_h, rect) * self.zoom;
                        if scale > 0.0 {
                            let v_flip = matches!(plane, Plane::Coronal | Plane::Sagittal);
                            let (pu_mm, pv_mm_raw) = in_plane_cursor_mm(self.cursor, plane, spacing);
                            let pv_mm  = if v_flip { phys_h - pv_mm_raw } else { pv_mm_raw };
                            let origin = rect.center() - Vec2::new(pu_mm * scale, pv_mm * scale);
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
