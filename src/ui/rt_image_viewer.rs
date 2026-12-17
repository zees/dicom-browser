//! Viewer for an **RT Image series** (plan-87): DRRs, portal, simulator and
//! fluence images.
//!
//! Each RT Image is a projection with its own geometry — gantry, couch and
//! collimator angle, SID, receptor position — so the series is not a stack and
//! is never built into a volume. The viewer lists the images in a filmstrip
//! (sorted by beam, by gantry angle or in series order; display-only, the
//! images are addressed by SOP UID) and shows the selected one large, with the
//! field it was taken through drawn from its own Exposure Sequence.
//!
//! Geometry runs through the isocenter plane of the gantry frame before the
//! collimator rotation, the frame [`rt_image_to_iso_plane`] maps pixels into:
//! a BLD point goes through [`bld_to_gantry`] and the inverse image map.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{
    Color32, ColorImage, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2,
};

use crate::config::ImageInterpolation;
use crate::model::{
    RtImage2d, RtImageHeader, RtImagePlane, bld_to_gantry, field_outline, magnification_to_iso,
    rt_image_to_iso_plane,
};
use crate::ui::mpr_viewer::PatientInfo;

const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 240, 240);
const TEXT_MUTED: Color32 = Color32::from_rgb(170, 170, 170);
const ACCENT: Color32 = Color32::from_rgb(120, 180, 255);
const FAILED: Color32 = Color32::from_rgb(230, 110, 110);
/// The jaw colour of the MLC views, so a field reads the same everywhere.
const FIELD: Color32 = Color32::from_rgb(255, 200, 80);
const AXIS: Color32 = Color32::from_rgb(120, 220, 160);

/// Longest edge of a filmstrip thumbnail, in pixels.
pub const THUMB_MAX: usize = 128;
const ROW_HEIGHT: f32 = 60.0;
const THUMB_SIDE: f32 = 52.0;
const STRIP_DEFAULT_WIDTH: f32 = 240.0;
/// Half-length of the beam-axis crosshair, mm at the isocenter.
const CROSSHAIR_MM: f32 = 15.0;

/// One decoded RT Image, as the worker hands it over: the image and its
/// filmstrip thumbnail, both built off the UI thread.
pub struct RtImageSetItem {
    pub image: Arc<RtImage2d>,
    pub thumb: ColorImage,
}

/// How the filmstrip is ordered. Display-only: selection, windows and the
/// workspace go by SOP UID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RtImageSort {
    /// Beam, then image kind (DRR before portal), then InstanceNumber; images
    /// without a beam last.
    #[default]
    Beam,
    /// Gantry angle 0…360; images without one last.
    Gantry,
    /// InstanceNumber.
    Series,
}

impl RtImageSort {
    fn label(self) -> &'static str {
        match self {
            RtImageSort::Beam => "Beam",
            RtImageSort::Gantry => "Gantry",
            RtImageSort::Series => "Series order",
        }
    }
}

/// What the workspace keeps of a viewer (plan-87 §6).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RtImagesState {
    #[serde(default)]
    pub selected_sop_uid: Option<String>,
    #[serde(default)]
    pub sort: RtImageSort,
    #[serde(default = "default_true")]
    pub show_field: bool,
}

fn default_true() -> bool {
    true
}

enum EntryState {
    Ready {
        image: Arc<RtImage2d>,
        /// Uploaded on first draw.
        thumb_pending: Option<ColorImage>,
        thumb: Option<TextureHandle>,
    },
    Failed(String),
}

struct Entry {
    sop_uid: String,
    state: EntryState,
}

impl Entry {
    fn header(&self) -> Option<&RtImageHeader> {
        match &self.state {
            EntryState::Ready { image, .. } => Some(&image.header),
            EntryState::Failed(_) => None,
        }
    }
}

pub struct RtImageViewer {
    pub patient: PatientInfo,
    pub series_description: Option<String>,

    /// In arrival order; the filmstrip order is [`display_order`].
    entries: Vec<Entry>,
    total: Option<usize>,
    done: bool,
    error: Option<String>,

    selected: Option<String>,
    /// Once the user picks an image, arrivals no longer move the selection.
    user_selected: bool,
    /// The image a restored workspace had selected, taken when it arrives.
    preferred: Option<String>,

    sort: RtImageSort,
    show_field: bool,
    /// W/L per image, by SOP UID; absent = the image's own window.
    windows: HashMap<String, (f64, f64)>,
    zoom: f32,
    /// Offset of the image centre from the view centre, screen points.
    pan: Vec2,
    strip_width: f32,

    tex: Option<TextureHandle>,
    /// `(sop, wc, ww)` the cached texture was built for.
    tex_key: Option<(String, u64, u64)>,
    image_interpolation: ImageInterpolation,
    /// Bring the selected row into view on the next draw (keyboard / wheel).
    scroll_to_selected: bool,
}

impl RtImageViewer {
    pub fn new(patient: PatientInfo, series_description: Option<String>) -> Self {
        let settings = crate::config::AppSettings::load_or_default();
        Self {
            patient,
            series_description,
            entries: Vec::new(),
            total: None,
            done: false,
            error: None,
            selected: None,
            user_selected: false,
            preferred: None,
            sort: RtImageSort::Beam,
            show_field: true,
            windows: HashMap::new(),
            zoom: 1.0,
            pan: Vec2::ZERO,
            strip_width: STRIP_DEFAULT_WIDTH,
            tex: None,
            tex_key: None,
            image_interpolation: settings.image_interpolation,
            scroll_to_selected: false,
        }
    }

    // ── Loading ─────────────────────────────────────────────────────────────

    pub fn set_total(&mut self, total: usize) {
        self.total = Some(total);
    }

    pub fn push_item(&mut self, item: RtImageSetItem) {
        let sop = item.image.sop_uid.clone();
        if self.entries.iter().any(|e| e.sop_uid == sop) {
            return;
        }
        self.entries.push(Entry {
            sop_uid: sop.clone(),
            state: EntryState::Ready {
                image: item.image,
                thumb_pending: Some(item.thumb),
                thumb: None,
            },
        });
        self.on_arrival(&sop);
    }

    pub fn push_failed(&mut self, sop_uid: String, error: String) {
        if self.entries.iter().any(|e| e.sop_uid == sop_uid) {
            return;
        }
        self.entries.push(Entry {
            sop_uid: sop_uid.clone(),
            state: EntryState::Failed(error),
        });
        self.on_arrival(&sop_uid);
    }

    /// The first image that arrives is selected until the user picks one; a
    /// workspace's saved selection wins when it arrives.
    fn on_arrival(&mut self, sop: &str) {
        if self.user_selected {
            return;
        }
        if self.preferred.as_deref() == Some(sop) {
            self.selected = Some(sop.to_owned());
            self.preferred = None;
            self.scroll_to_selected = true;
        } else if self.selected.is_none() {
            self.selected = Some(sop.to_owned());
        }
    }

    /// The worker finished. `error` when nothing could be retrieved at all.
    pub fn set_done(&mut self, error: Option<String>) {
        self.done = true;
        self.error = error;
        // A saved selection that never arrived: the first image stays.
        self.preferred = None;
    }

    pub fn is_loading(&self) -> bool {
        !self.done
    }

    pub fn set_image_interpolation(&mut self, interp: ImageInterpolation) {
        if self.image_interpolation != interp {
            self.image_interpolation = interp;
            self.tex_key = None;
        }
    }

    // ── Workspace ───────────────────────────────────────────────────────────

    pub fn capture_state(&self) -> RtImagesState {
        RtImagesState {
            selected_sop_uid: self.selected.clone(),
            sort: self.sort,
            show_field: self.show_field,
        }
    }

    pub fn restore_state(&mut self, state: &RtImagesState) {
        self.sort = state.sort;
        self.show_field = state.show_field;
        self.preferred = state.selected_sop_uid.clone();
        if let Some(sop) = self.preferred.clone()
            && self.entries.iter().any(|e| e.sop_uid == sop)
        {
            self.selected = Some(sop);
            self.preferred = None;
        }
    }

    /// The tab tooltip's first line.
    pub fn summary(&self) -> String {
        let n = self.entries.len();
        match self.total {
            Some(t) if !self.done && t > n => format!("RT Images · {n} / {t} loaded"),
            _ => format!("RT Images · {n} image{}", if n == 1 { "" } else { "s" }),
        }
    }

    // ── Selection ───────────────────────────────────────────────────────────

    fn order(&self) -> Vec<usize> {
        let headers: Vec<Option<&RtImageHeader>> = self.entries.iter().map(Entry::header).collect();
        display_order(&headers, self.sort)
    }

    fn select(&mut self, sop: &str) {
        self.selected = Some(sop.to_owned());
        self.user_selected = true;
    }

    /// Move the selection by `delta` rows in display order, clamped.
    fn step(&mut self, delta: isize) {
        let order = self.order();
        if order.is_empty() {
            return;
        }
        let cur = self
            .selected
            .as_deref()
            .and_then(|s| order.iter().position(|&i| self.entries[i].sop_uid == s))
            .unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, order.len() as isize - 1) as usize;
        let sop = self.entries[order[next]].sop_uid.clone();
        self.select(&sop);
        self.scroll_to_selected = true;
    }

    fn selected_entry(&self) -> Option<&Entry> {
        let sop = self.selected.as_deref()?;
        self.entries.iter().find(|e| e.sop_uid == sop)
    }

    // ── Rendering ───────────────────────────────────────────────────────────

    pub fn show(&mut self, ui: &mut egui::Ui) {
        self.show_header(ui);
        ui.separator();

        let outer = ui.available_rect_before_wrap();
        if outer.width() < 80.0 || outer.height() < 40.0 {
            return;
        }
        let gap = 6.0;
        self.strip_width = self
            .strip_width
            .clamp(140.0, (outer.width() * 0.5).max(140.0));
        let strip_rect =
            Rect::from_min_size(outer.min, Vec2::new(self.strip_width, outer.height()));
        let image_rect =
            Rect::from_min_max(Pos2::new(strip_rect.max.x + gap, outer.min.y), outer.max);

        let td = egui::Layout::top_down(egui::Align::Min);
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(strip_rect).layout(td),
            |ui| self.show_strip(ui),
        );

        // The divider is the resize handle.
        let divider = Rect::from_min_max(
            Pos2::new(strip_rect.max.x, outer.min.y),
            Pos2::new(strip_rect.max.x + gap, outer.max.y),
        );
        let handle = ui.interact(
            divider,
            ui.make_persistent_id("rt_image_strip_divider"),
            Sense::drag(),
        );
        if handle.hovered() || handle.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if handle.dragged() {
            self.strip_width += handle.drag_delta().x;
        }
        ui.painter().vline(
            divider.center().x,
            outer.y_range(),
            Stroke::new(1.0, Color32::from_gray(60)),
        );

        ui.scope_builder(
            egui::UiBuilder::new().max_rect(image_rect).layout(td),
            |ui| self.show_image(ui),
        );
        ui.allocate_rect(outer, Sense::hover());
    }

    /// Who and what is on screen, the progress, and the view controls.
    fn show_header(&mut self, ui: &mut egui::Ui) {
        let mut sort = self.sort;
        let mut show_field = self.show_field;
        let mut reset_window = false;
        let custom_window = self
            .selected
            .as_deref()
            .is_some_and(|s| self.windows.contains_key(s));
        let mut fit = false;
        ui.horizontal(|ui| {
            let who = match (self.patient.name.trim(), self.patient.id.trim()) {
                ("", "") => "Unknown patient".to_owned(),
                ("", id) => id.to_owned(),
                (name, "") => name.to_owned(),
                (name, id) => format!("{name} · {id}"),
            };
            ui.label(RichText::new(who).strong().color(TEXT_PRIMARY));
            if let Some(desc) = self.series_description.as_deref().filter(|d| !d.is_empty()) {
                ui.label(RichText::new(desc).color(TEXT_MUTED));
            }
            ui.label(RichText::new(self.summary()).small().color(TEXT_MUTED));
            if !self.done {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.zoom != 1.0 || self.pan != Vec2::ZERO {
                    fit |= ui
                        .button(format!("Fit ({:.0}%)", self.zoom * 100.0))
                        .on_hover_text("Fit the image to the view (or double-click it)")
                        .clicked();
                }
                if custom_window {
                    reset_window |= ui
                        .button("Reset W/L")
                        .on_hover_text("Back to the image's own window")
                        .clicked();
                }
                ui.checkbox(&mut show_field, "Field").on_hover_text(
                    "Jaws, MLC and beam axis from the image's own Exposure Sequence",
                );
                egui::ComboBox::from_id_salt("rt_image_sort")
                    .selected_text(sort.label())
                    .show_ui(ui, |ui| {
                        for s in [RtImageSort::Beam, RtImageSort::Gantry, RtImageSort::Series] {
                            ui.selectable_value(&mut sort, s, s.label());
                        }
                    });
                ui.label(RichText::new("Sort").small().color(TEXT_MUTED));
            });
        });
        if sort != self.sort {
            self.sort = sort;
            self.scroll_to_selected = true;
        }
        self.show_field = show_field;
        if reset_window && let Some(s) = self.selected.clone() {
            self.windows.remove(&s);
        }
        if fit {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
        }
    }

    fn show_strip(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = &self.error {
            ui.label(RichText::new(err).color(FAILED));
        }
        let order = self.order();
        let groups = self.sort == RtImageSort::Beam && beams_have_several_images(&self.entries);
        let placeholders = self
            .total
            .filter(|_| !self.done)
            .map_or(0, |t| t.saturating_sub(self.entries.len()));
        let ctx = ui.ctx().clone();
        let mut clicked: Option<String> = None;
        let scroll_to = std::mem::take(&mut self.scroll_to_selected);
        let selected = self.selected.clone();

        // Thumbnails are uploaded here, on the UI thread, the first time a
        // row is drawn.
        for e in &mut self.entries {
            if let EntryState::Ready {
                thumb_pending,
                thumb,
                ..
            } = &mut e.state
                && let Some(img) = thumb_pending.take()
            {
                *thumb = Some(ctx.load_texture(
                    format!("rt_image_thumb_{}", e.sop_uid),
                    img,
                    TextureOptions::LINEAR,
                ));
            }
        }

        egui::ScrollArea::vertical()
            .id_salt("rt_image_strip")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut last_beam: Option<Option<i32>> = None;
                for &i in &order {
                    let entry = &self.entries[i];
                    if groups {
                        let beam = entry.header().and_then(|h| h.referenced_beam_number);
                        if last_beam != Some(beam) {
                            last_beam = Some(beam);
                            let first_label = entry.header().map_or("", |h| h.label.as_str());
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(group_title(beam, first_label))
                                    .small()
                                    .strong()
                                    .color(ACCENT),
                            );
                        }
                    }
                    let is_sel = selected.as_deref() == Some(entry.sop_uid.as_str());
                    let resp = strip_row(ui, entry, is_sel);
                    if resp.clicked() {
                        clicked = Some(entry.sop_uid.clone());
                    }
                    if is_sel && scroll_to {
                        resp.scroll_to_me(None);
                    }
                }
                for _ in 0..placeholders {
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), ROW_HEIGHT),
                        Sense::hover(),
                    );
                    let p = ui.painter();
                    let thumb = Rect::from_min_size(
                        rect.min + Vec2::new(4.0, (ROW_HEIGHT - THUMB_SIDE) / 2.0),
                        Vec2::splat(THUMB_SIDE),
                    );
                    p.rect_filled(thumb, 2.0, Color32::from_gray(30));
                    p.text(
                        Pos2::new(thumb.max.x + 8.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        "Loading…",
                        egui::FontId::proportional(12.0),
                        TEXT_MUTED,
                    );
                }
            });
        if let Some(sop) = clicked {
            self.select(&sop);
        }
    }

    fn show_image(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::BLACK);

        // Keys move through the strip unless a text field has focus.
        if ui.ctx().memory(|m| m.focused().is_none()) {
            let (up, down) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::ArrowDown),
                )
            });
            if up {
                self.step(-1);
            }
            if down {
                self.step(1);
            }
        }

        // Plain wheel steps through the images, Ctrl+wheel zooms. Raw wheel
        // events, not the smoothed delta, which would step several times per
        // notch.
        let (wheel, ctrl_wheel) = if response.hovered() {
            ui.input(|i| {
                let mut wheel = 0.0;
                let mut ctrl = 0.0;
                for e in &i.events {
                    if let egui::Event::MouseWheel {
                        delta, modifiers, ..
                    } = e
                    {
                        if modifiers.ctrl || modifiers.command {
                            ctrl += delta.y;
                        } else {
                            wheel += delta.y;
                        }
                    }
                }
                (wheel, ctrl)
            })
        } else {
            (0.0, 0.0)
        };
        if wheel != 0.0 {
            self.step(if wheel > 0.0 { -1 } else { 1 });
        }

        let Some(entry) = self.selected_entry() else {
            let msg = if self.done {
                "This series contains no displayable RT Images."
            } else {
                "Loading RT Images…"
            };
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                msg,
                egui::FontId::proportional(14.0),
                TEXT_MUTED,
            );
            return;
        };
        let image = match &entry.state {
            EntryState::Failed(err) => {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("This RT Image could not be shown:\n{err}"),
                    egui::FontId::proportional(14.0),
                    FAILED,
                );
                return;
            }
            EntryState::Ready { image, .. } => Arc::clone(image),
        };

        // ── Window / level: right-drag, per image ────────────────────────────
        let (mut wc, mut ww) = self
            .windows
            .get(&image.sop_uid)
            .copied()
            .unwrap_or(image.window);
        if response.dragged_by(egui::PointerButton::Secondary) {
            let d = response.drag_delta();
            if d != Vec2::ZERO {
                // Scaled to the image's own range: an EPID image spans tens of
                // thousands of values, a CT-derived DRR a few thousand.
                let per_point = (image.window.1 / 300.0).max(1e-6);
                ww = (ww + d.x as f64 * per_point).max(per_point);
                wc -= d.y as f64 * per_point;
                self.windows.insert(image.sop_uid.clone(), (wc, ww));
            }
        }

        // ── Placement: physical aspect, fitted, then zoom and pan ────────────
        let [dr, dc] = image.header.pixel_spacing_mm.unwrap_or([1.0, 1.0]);
        let phys = Vec2::new(
            image.cols as f32 * dc.max(1e-6),
            image.rows as f32 * dr.max(1e-6),
        );
        let fit = (rect.width() / phys.x).min(rect.height() / phys.y);
        if ctrl_wheel != 0.0 {
            let new_zoom = crate::ui::zoom::zoom_by_scroll(self.zoom, ctrl_wheel);
            // Zoom about the pointer: the point under it stays put.
            if let Some(p) = response.hover_pos() {
                let off = p - (rect.center() + self.pan);
                self.pan += off - off * (new_zoom / self.zoom);
            }
            self.zoom = new_zoom;
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            self.pan += response.drag_delta();
        }
        if response.double_clicked() {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
        }
        let draw = Rect::from_center_size(rect.center() + self.pan, phys * fit * self.zoom);

        if let Some(tex) = self.ensure_texture(ui.ctx(), &image, wc, ww) {
            painter.image(
                tex.id(),
                draw,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }

        let to_screen = |col: f32, row: f32| -> Pos2 {
            Pos2::new(
                draw.min.x + (col + 0.5) / image.cols as f32 * draw.width(),
                draw.min.y + (row + 0.5) / image.rows as f32 * draw.height(),
            )
        };
        let from_screen = |p: Pos2| -> [f32; 2] {
            [
                (p.x - draw.min.x) / draw.width() * image.cols as f32 - 0.5,
                (p.y - draw.min.y) / draw.height() * image.rows as f32 - 0.5,
            ]
        };

        let map = rt_image_to_iso_plane(&image);
        if self.show_field
            && let Some(inv) = map.and_then(|m| m.inverse())
        {
            let image_painter = painter.with_clip_rect(draw.intersect(rect));
            let h = &image.header;
            for (k, exposure) in h.exposures.iter().enumerate() {
                let coll = h.exposure_collimator_deg(exposure);
                for line in field_outline(&exposure.bld) {
                    let pts: Vec<Pos2> = line
                        .iter()
                        .map(|&p| {
                            let [c, r] = inv.map(bld_to_gantry(coll, p));
                            to_screen(c, r)
                        })
                        .collect();
                    draw_polyline(&image_painter, &pts, k);
                }
            }
            // The beam axis, with short arms along the gantry frame's X and Y.
            let axis = |u: f32, v: f32| {
                let [c, r] = inv.map([u, v]);
                to_screen(c, r)
            };
            let stroke = Stroke::new(1.5, AXIS);
            image_painter.line_segment([axis(-CROSSHAIR_MM, 0.0), axis(CROSSHAIR_MM, 0.0)], stroke);
            image_painter.line_segment([axis(0.0, -CROSSHAIR_MM), axis(0.0, CROSSHAIR_MM)], stroke);
        }

        self.draw_corner_text(&painter, rect, &image, map.is_some(), wc, ww);

        // ── Hover readout ────────────────────────────────────────────────────
        if let Some(p) = response.hover_pos()
            && draw.contains(p)
        {
            let [c, r] = from_screen(p);
            let (ci, ri) = (c.round(), r.round());
            if ci >= 0.0 && ri >= 0.0 && (ci as usize) < image.cols && (ri as usize) < image.rows {
                let value = image.pixels[ri as usize * image.cols + ci as usize];
                let mut text = format!("({ci:.0}, {ri:.0})  value {value:.0}");
                if let Some(m) = map {
                    let [u, v] = m.map(c, r);
                    text.push_str(&format!("  ·  iso ({u:.1}, {v:.1}) mm"));
                }
                painter.text(
                    rect.right_bottom() + Vec2::new(-8.0, -8.0),
                    egui::Align2::RIGHT_BOTTOM,
                    text,
                    egui::FontId::monospace(12.0),
                    TEXT_PRIMARY,
                );
            }
        }
    }

    fn draw_corner_text(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        image: &RtImage2d,
        placed: bool,
        wc: f64,
        ww: f64,
    ) {
        let h = &image.header;
        let font = egui::FontId::proportional(13.0);
        let pad = Vec2::new(8.0, 8.0);

        // Top left: what the image is.
        let mut tl = vec![row_title(h)];
        if !h.acquired.is_empty() {
            tl.push(h.acquired.clone());
        }
        painter.text(
            rect.left_top() + pad,
            egui::Align2::LEFT_TOP,
            tl.join("\n"),
            font.clone(),
            TEXT_PRIMARY,
        );

        // Top right: the geometry.
        let mut tr = vec![angles_line(h)];
        tr.push(geometry_line(h));
        if let Some(mu) = h.meterset() {
            tr.push(format!("{mu:.1} MU"));
        }
        painter.text(
            rect.right_top() + Vec2::new(-pad.x, pad.y),
            egui::Align2::RIGHT_TOP,
            tr.join("\n"),
            font.clone(),
            TEXT_PRIMARY,
        );

        // Bottom left: where in the series, the window, what the field is.
        let order = self.order();
        let pos = order
            .iter()
            .position(|&i| self.entries[i].sop_uid == image.sop_uid)
            .map_or(0, |p| p + 1);
        let mut bl = vec![format!("Image {pos} / {}", order.len())];
        if h.number_of_frames > 1 {
            bl.push(format!("frame 1 / {}", h.number_of_frames));
        }
        bl.push(format!("W {ww:.0}  L {wc:.0}"));
        if self.show_field {
            bl.push(field_note(h, placed));
        }
        painter.text(
            rect.left_bottom() + Vec2::new(pad.x, -pad.y),
            egui::Align2::LEFT_BOTTOM,
            bl.join("\n"),
            font,
            TEXT_MUTED,
        );
    }

    fn ensure_texture(
        &mut self,
        ctx: &egui::Context,
        image: &RtImage2d,
        wc: f64,
        ww: f64,
    ) -> Option<TextureHandle> {
        let key = (image.sop_uid.clone(), wc.to_bits(), ww.to_bits());
        if self.tex_key.as_ref() != Some(&key) {
            let color = rt_image_color(image, (wc, ww));
            let options = match self.image_interpolation {
                ImageInterpolation::Linear => TextureOptions::LINEAR,
                ImageInterpolation::Nearest => TextureOptions::NEAREST,
            };
            match &mut self.tex {
                // `set` keeps the handle; a W/L drag re-uploads in place.
                Some(tex) => tex.set(color, options),
                None => self.tex = Some(ctx.load_texture("rt_image_main", color, options)),
            }
            self.tex_key = Some(key);
        }
        self.tex.clone()
    }
}

/// One filmstrip row: thumbnail and two lines of text.
fn strip_row(ui: &mut egui::Ui, entry: &Entry, selected: bool) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_HEIGHT), Sense::click());
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, 3.0, ACCENT.gamma_multiply(0.25));
    } else if resp.hovered() {
        p.rect_filled(rect, 3.0, Color32::from_gray(40));
    }
    let thumb_box = Rect::from_min_size(
        rect.min + Vec2::new(4.0, (ROW_HEIGHT - THUMB_SIDE) / 2.0),
        Vec2::splat(THUMB_SIDE),
    );
    p.rect_filled(thumb_box, 2.0, Color32::BLACK);
    let text_x = thumb_box.max.x + 8.0;
    match &entry.state {
        EntryState::Ready { image, thumb, .. } => {
            if let Some(tex) = thumb {
                let size = tex.size_vec2();
                let s = (THUMB_SIDE / size.x).min(THUMB_SIDE / size.y);
                let r = Rect::from_center_size(thumb_box.center(), size * s);
                p.image(
                    tex.id(),
                    r,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            let h = &image.header;
            p.text(
                Pos2::new(text_x, rect.center().y - 2.0),
                egui::Align2::LEFT_BOTTOM,
                row_title(h),
                egui::FontId::proportional(13.0),
                TEXT_PRIMARY,
            );
            p.text(
                Pos2::new(text_x, rect.center().y + 2.0),
                egui::Align2::LEFT_TOP,
                row_detail(h),
                egui::FontId::proportional(11.5),
                TEXT_MUTED,
            );
            let tip = row_tooltip(h, &entry.sop_uid);
            resp.on_hover_text(tip)
        }
        EntryState::Failed(err) => {
            p.text(
                Pos2::new(text_x, rect.center().y),
                egui::Align2::LEFT_CENTER,
                "Could not load",
                egui::FontId::proportional(13.0),
                FAILED,
            );
            let tip = format!("{err}\nSOP Instance UID: {}", entry.sop_uid);
            resp.on_hover_text(tip)
        }
    }
}

/// Exposure `k`'s outline: the first solid, later ones dashed, so a double
/// exposure (open field + treatment field) shows as two distinct shapes.
fn draw_polyline(painter: &egui::Painter, pts: &[Pos2], k: usize) {
    let stroke = Stroke::new(2.0, FIELD);
    if k == 0 {
        painter.add(egui::Shape::line(pts.to_vec(), stroke));
    } else {
        let dash = 4.0 + 3.0 * k as f32;
        painter.extend(egui::Shape::dashed_line(pts, stroke, dash, dash * 0.6));
    }
}

/// The image windowed to grey, inverted where its photometric interpretation
/// and intensity sign say so. Shared with the MLC pane's DRR background.
pub(crate) fn rt_image_color(img: &RtImage2d, window: (f64, f64)) -> ColorImage {
    let (center, width) = window;
    let width = width.max(1e-6);
    let lo = center - width / 2.0;
    let gray: Vec<u8> = img
        .pixels
        .iter()
        .map(|&p| {
            let g = ((p as f64 - lo) / width).clamp(0.0, 1.0);
            let g = if img.invert { 1.0 - g } else { g };
            (g * 255.0).round() as u8
        })
        .collect();
    ColorImage::from_gray([img.cols, img.rows], &gray)
}

/// A filmstrip thumbnail: the image in its own window, box-filtered down so
/// its longer edge is at most [`THUMB_MAX`] pixels and its physical aspect
/// (non-square pixels) is kept. Runs on the worker.
pub fn make_thumbnail(img: &RtImage2d) -> ColorImage {
    let [dr, dc] = img.header.pixel_spacing_mm.unwrap_or([1.0, 1.0]);
    let (w_mm, h_mm) = (
        img.cols as f32 * dc.max(1e-6),
        img.rows as f32 * dr.max(1e-6),
    );
    let scale = THUMB_MAX as f32 / w_mm.max(h_mm);
    let tw = ((w_mm * scale).round() as usize).clamp(1, THUMB_MAX);
    let th = ((h_mm * scale).round() as usize).clamp(1, THUMB_MAX);
    let (center, width) = img.window;
    let width = width.max(1e-6);
    let lo = center - width / 2.0;
    let mut gray = Vec::with_capacity(tw * th);
    for ty in 0..th {
        let r0 = ty * img.rows / th;
        let r1 = ((ty + 1) * img.rows / th).max(r0 + 1).min(img.rows);
        for tx in 0..tw {
            let c0 = tx * img.cols / tw;
            let c1 = ((tx + 1) * img.cols / tw).max(c0 + 1).min(img.cols);
            let mut sum = 0.0f64;
            let mut n = 0usize;
            for r in r0..r1 {
                for c in c0..c1 {
                    sum += img.pixels[r * img.cols + c] as f64;
                    n += 1;
                }
            }
            let mean = if n == 0 { 0.0 } else { sum / n as f64 };
            let g = ((mean - lo) / width).clamp(0.0, 1.0);
            let g = if img.invert { 1.0 - g } else { g };
            gray.push((g * 255.0).round() as u8);
        }
    }
    ColorImage::from_gray([tw, th], &gray)
}

// ── Pure helpers (unit-tested) ────────────────────────────────────────────────

/// The filmstrip order: indices into `headers` (arrival order). Failed images
/// (`None`) go last, in arrival order.
pub(crate) fn display_order(headers: &[Option<&RtImageHeader>], sort: RtImageSort) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..headers.len()).collect();
    let inst = |h: &RtImageHeader| h.instance_number.unwrap_or(i32::MAX);
    idx.sort_by(|&a, &b| {
        let (ha, hb) = match (headers[a], headers[b]) {
            (Some(ha), Some(hb)) => (ha, hb),
            (Some(_), None) => return std::cmp::Ordering::Less,
            (None, Some(_)) => return std::cmp::Ordering::Greater,
            (None, None) => return a.cmp(&b),
        };
        let by_beam = |h: &RtImageHeader| {
            (
                h.referenced_beam_number.is_none(),
                h.referenced_beam_number.unwrap_or(0),
            )
        };
        let ord = match sort {
            RtImageSort::Beam => by_beam(ha)
                .cmp(&by_beam(hb))
                .then(ha.kind.sort_rank().cmp(&hb.kind.sort_rank()))
                .then(inst(ha).cmp(&inst(hb))),
            RtImageSort::Gantry => {
                let g = |h: &RtImageHeader| h.gantry_deg().map(|g| g.rem_euclid(360.0));
                match (g(ha), g(hb)) {
                    (Some(x), Some(y)) => x.total_cmp(&y),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                }
                .then(by_beam(ha).cmp(&by_beam(hb)))
                .then(inst(ha).cmp(&inst(hb)))
            }
            RtImageSort::Series => inst(ha).cmp(&inst(hb)),
        };
        // Arrival order breaks the remaining ties, so the order is stable.
        ord.then(a.cmp(&b))
    });
    idx
}

/// Whether some beam has more than one image (a DRR + portal pair): only
/// then are group headers worth their space.
fn beams_have_several_images(entries: &[Entry]) -> bool {
    let mut seen = std::collections::HashSet::new();
    entries
        .iter()
        .filter_map(|e| e.header().and_then(|h| h.referenced_beam_number))
        .any(|b| !seen.insert(b))
}

fn group_title(beam: Option<i32>, first_label: &str) -> String {
    match beam {
        Some(b) if first_label.is_empty() => format!("Beam {b}"),
        Some(b) => format!("Beam {b} · {first_label}"),
        None => "No beam reference".to_owned(),
    }
}

/// Row line 1: label, kind and beam — `A3-DRR · DRR · Beam 3`. The RT Image
/// Description is never used: Eclipse writes a window-preset string there.
pub(crate) fn row_title(h: &RtImageHeader) -> String {
    let mut s = if h.label.is_empty() {
        "(no label)".to_owned()
    } else {
        h.label.clone()
    };
    s.push_str(" · ");
    s.push_str(h.kind.label());
    if let Some(b) = h.referenced_beam_number {
        s.push_str(&format!(" · Beam {b}"));
    }
    s
}

fn angle(v: Option<f32>) -> String {
    v.map_or_else(|| "–".to_owned(), |a| format!("{a:.0}°"))
}

/// Gantry, collimator, couch.
pub(crate) fn angles_line(h: &RtImageHeader) -> String {
    format!(
        "G {} · C {} · T {}",
        angle(h.gantry_deg()),
        angle(h.collimator_deg()),
        angle(h.couch_deg())
    )
}

/// Row line 2: the angles, and the meterset only when it is above zero.
pub(crate) fn row_detail(h: &RtImageHeader) -> String {
    let mut s = angles_line(h);
    if let Some(mu) = h.meterset() {
        s.push_str(&format!(" · {mu:.1} MU"));
    }
    s
}

/// SID, SAD and the scale the field is drawn with — named, because SID = SAD
/// (plan-87 §4) is exactly the case a reader must be able to see.
fn geometry_line(h: &RtImageHeader) -> String {
    let mm = |v: Option<f32>| v.map_or_else(|| "–".to_owned(), |x| format!("{x:.0}"));
    let mut s = format!("SID {} · SAD {} mm", mm(h.sid_mm), mm(h.sad_mm));
    s.push_str(&format!(" · ×{:.3} to iso", magnification_to_iso(h)));
    if h.receptor_angle_deg != 0.0 {
        s.push_str(&format!(" · receptor {:.0}°", h.receptor_angle_deg));
    }
    s
}

/// What the overlay shows, or why it shows nothing.
fn field_note(h: &RtImageHeader, placed: bool) -> String {
    if h.plane == RtImagePlane::NonNormal {
        return "Field: not shown, image not normal to the beam".to_owned();
    }
    if !placed {
        return "Field: not shown, no Image Plane Pixel Spacing".to_owned();
    }
    let with_field: Vec<_> = h.exposures.iter().filter(|e| !e.bld.is_empty()).collect();
    if with_field.is_empty() {
        return "Field: none in the Exposure Sequence".to_owned();
    }
    let mut parts = Vec::new();
    if let Some(e) = with_field.first() {
        if let (Some(x), Some(y)) = (e.bld.jaws_x_mm, e.bld.jaws_y_mm) {
            parts.push(format!("jaws {:.0} × {:.0} mm", x[1] - x[0], y[1] - y[0]));
        }
        if let Some(m) = &e.bld.mlc {
            parts.push(match m.def.layers.len() {
                1 => "MLC".to_owned(),
                n => format!("MLC, {n} layers"),
            });
        }
    }
    if with_field.len() > 1 {
        let mus: Vec<String> = with_field
            .iter()
            .map(|e| {
                e.meterset
                    .map_or_else(|| "–".to_owned(), |m| format!("{m:.1}"))
            })
            .collect();
        parts.push(format!(
            "{} exposures ({} MU)",
            with_field.len(),
            mus.join(" / ")
        ));
    }
    format!("Field: {}", parts.join(" · "))
}

fn row_tooltip(h: &RtImageHeader, sop_uid: &str) -> String {
    let mut lines = vec![row_title(h), row_detail(h)];
    if let Some(f) = h.fraction_number {
        lines.push(format!("Fraction {f}"));
    }
    if !h.acquired.is_empty() {
        lines.push(h.acquired.clone());
    }
    if !h.description.is_empty() {
        lines.push(format!("RT Image Description: {}", h.description));
    }
    lines.push(format!("SOP Instance UID: {sop_uid}"));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RtImageExposure, RtImageKind};

    fn header(
        beam: Option<i32>,
        kind: RtImageKind,
        instance: i32,
        gantry: Option<f32>,
    ) -> RtImageHeader {
        RtImageHeader {
            referenced_beam_number: beam,
            kind,
            instance_number: Some(instance),
            gantry_angle_deg: gantry,
            ..RtImageHeader::default()
        }
    }

    #[test]
    fn by_beam_then_drr_before_portal_then_instance_with_no_beam_last() {
        let hs = [
            header(Some(2), RtImageKind::Portal, 1, Some(90.0)),
            header(None, RtImageKind::Drr, 2, Some(0.0)),
            header(Some(2), RtImageKind::Drr, 3, Some(90.0)),
            header(Some(1), RtImageKind::Portal, 5, Some(0.0)),
            header(Some(1), RtImageKind::Portal, 4, Some(0.0)),
        ];
        let refs: Vec<Option<&RtImageHeader>> = hs.iter().map(Some).collect();
        assert_eq!(display_order(&refs, RtImageSort::Beam), [4, 3, 2, 0, 1]);
    }

    #[test]
    fn by_gantry_wraps_into_0_to_360_and_puts_missing_angles_last() {
        let hs = [
            header(Some(1), RtImageKind::Drr, 1, Some(-90.0)), // 270
            header(Some(2), RtImageKind::Drr, 2, None),
            header(Some(3), RtImageKind::Drr, 3, Some(30.0)),
            header(Some(4), RtImageKind::Drr, 4, Some(0.0)),
        ];
        let refs: Vec<Option<&RtImageHeader>> = hs.iter().map(Some).collect();
        assert_eq!(display_order(&refs, RtImageSort::Gantry), [3, 2, 0, 1]);
    }

    #[test]
    fn an_exposure_angle_counts_when_the_image_has_none() {
        let mut h = header(Some(1), RtImageKind::Drr, 1, None);
        h.exposures = vec![RtImageExposure {
            gantry_angle_deg: Some(10.0),
            ..RtImageExposure::default()
        }];
        let other = header(Some(2), RtImageKind::Drr, 2, Some(5.0));
        let refs = [Some(&h), Some(&other)];
        assert_eq!(display_order(&refs, RtImageSort::Gantry), [1, 0]);
    }

    #[test]
    fn series_order_is_instance_number_and_failures_go_last() {
        let hs = [
            header(Some(1), RtImageKind::Drr, 3, None),
            header(Some(2), RtImageKind::Drr, 1, None),
        ];
        let refs = [None, Some(&hs[0]), None, Some(&hs[1])];
        assert_eq!(display_order(&refs, RtImageSort::Series), [3, 1, 0, 2]);
    }

    /// Dataset R: label, kind and beam; no MU for a DRR; no description.
    #[test]
    fn rows_read_label_kind_beam_and_angles_without_zero_mu() {
        let mut h = header(Some(3), RtImageKind::Drr, 2, Some(60.0));
        h.label = "A3-DRR".into();
        h.description = "MultiWindow1.0 50 0 1".into();
        h.collimator_angle_deg = Some(0.0);
        h.patient_support_angle_deg = Some(0.0);
        h.exposures = vec![RtImageExposure {
            meterset: Some(0.0),
            ..RtImageExposure::default()
        }];
        assert_eq!(row_title(&h), "A3-DRR · DRR · Beam 3");
        assert_eq!(row_detail(&h), "G 60° · C 0° · T 0°");
        assert!(!row_title(&h).contains("MultiWindow"));
        assert!(!row_detail(&h).contains("MultiWindow"));

        h.exposures[0].meterset = Some(12.0);
        assert_eq!(row_detail(&h), "G 60° · C 0° · T 0° · 12.0 MU");
        h.label.clear();
        h.referenced_beam_number = None;
        h.gantry_angle_deg = None;
        assert_eq!(row_title(&h), "(no label) · DRR");
        assert!(row_detail(&h).starts_with("G – "));
    }

    #[test]
    fn the_geometry_line_names_the_scale_used() {
        let h = RtImageHeader {
            sid_mm: Some(1513.0),
            sad_mm: Some(1513.0),
            ..RtImageHeader::default()
        };
        assert_eq!(geometry_line(&h), "SID 1513 · SAD 1513 mm · ×1.000 to iso");
    }

    fn image(rows: usize, cols: usize, spacing: [f32; 2]) -> RtImage2d {
        RtImage2d {
            sop_uid: "x".into(),
            rows,
            cols,
            pixels: (0..rows * cols).map(|i| i as f32).collect(),
            window: (0.0, 1.0),
            invert: false,
            header: RtImageHeader {
                pixel_spacing_mm: Some(spacing),
                ..RtImageHeader::default()
            },
        }
    }

    #[test]
    fn a_thumbnail_fits_the_bound_and_keeps_the_physical_aspect() {
        let t = make_thumbnail(&image(512, 512, [1.0, 1.0]));
        assert_eq!(t.size, [THUMB_MAX, THUMB_MAX]);
        // 100 rows of 2 mm by 400 columns of 0.5 mm: 200 × 200 mm, square.
        let t = make_thumbnail(&image(100, 400, [2.0, 0.5]));
        assert_eq!(t.size, [THUMB_MAX, THUMB_MAX]);
        // A wide image stays wide.
        let t = make_thumbnail(&image(10, 40, [1.0, 1.0]));
        assert_eq!(t.size, [THUMB_MAX, 32]);
    }

    #[test]
    fn the_saved_selection_wins_when_it_arrives() {
        let mut v = RtImageViewer::new(PatientInfo::default(), None);
        v.restore_state(&RtImagesState {
            selected_sop_uid: Some("b".into()),
            sort: RtImageSort::Gantry,
            show_field: false,
        });
        let item = |sop: &str| RtImageSetItem {
            image: Arc::new(RtImage2d {
                sop_uid: sop.into(),
                ..image(2, 2, [1.0, 1.0])
            }),
            thumb: ColorImage::new([1, 1], vec![Color32::BLACK]),
        };
        v.push_item(item("a"));
        assert_eq!(v.selected.as_deref(), Some("a"), "first arrival meanwhile");
        v.push_item(item("b"));
        assert_eq!(v.selected.as_deref(), Some("b"));
        let s = v.capture_state();
        assert_eq!(s.sort, RtImageSort::Gantry);
        assert!(!s.show_field);
    }

    #[test]
    fn a_saved_selection_that_never_arrives_leaves_the_first_image() {
        let mut v = RtImageViewer::new(PatientInfo::default(), None);
        v.restore_state(&RtImagesState {
            selected_sop_uid: Some("gone".into()),
            ..RtImagesState::default()
        });
        v.push_failed("a".into(), "bad".into());
        v.set_done(None);
        assert_eq!(v.selected.as_deref(), Some("a"));
        assert!(v.preferred.is_none());
    }
}
