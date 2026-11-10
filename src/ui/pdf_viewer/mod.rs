//! Preview of an Encapsulated PDF instance (plan-63 §5).
//!
//! A *brief* preview — title, page count and the pages at fit-width, enough to
//! tell the right report from the wrong one, plus Ctrl+F to find a word in it
//! ([`search`]). Real reading is one click away in the system PDF viewer
//! (*Open in PDF viewer*, or a double-click on a page), so there is
//! deliberately no zoom or text selection here.
//!
//! Pages are rasterised off the UI thread by a per-tab render thread
//! ([`render`]); only the visible pages ±2 hold textures, the rest are white
//! placeholders of the right aspect ratio, so the scroll extent is exact from
//! the start and memory stays bounded however long the document is.

mod render;
mod search;

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dicom_object::InMemDicomObject;
use egui::{Color32, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2};

use crate::dicomhelper::encapsulated_doc::{EncapsulatedPdf, extract_pdf, pdf_file_name};
use crate::model::pdf_doc::MAX_RENDER_WIDTH_PX;
use render::{Reply, Request};

/// Vertical gap between pages and above the first one.
const PAGE_GAP: f32 = 8.0;
/// Horizontal margin left and right of the pages.
const SIDE_PAD: f32 = 8.0;
/// How long the panel width must hold still before pages re-render at it;
/// until then the old textures are shown scaled.
const WIDTH_SETTLE: Duration = Duration::from_millis(150);
/// Textures are kept for this many pages above and below the visible ones.
const KEEP_MARGIN: usize = 2;

/// What the viewer asks of the app — the things it cannot do on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdfViewerAction {
    /// Hand the document to the system PDF viewer.
    OpenExternally,
}

#[derive(Default)]
enum State {
    #[default]
    Empty,
    /// The instance has no usable document, or the PDF did not open.
    Error(String),
    /// Extracted; the render thread is parsing it.
    Opening,
    Ready,
}

struct PageTexture {
    texture: TextureHandle,
    /// The render width this texture was made at; a texture at another width
    /// is shown scaled while its replacement renders.
    width_px: u32,
}

struct RenderLink {
    requests: mpsc::Sender<Request>,
    replies: mpsc::Receiver<Reply>,
}

#[derive(Default)]
pub struct PdfViewer {
    sop_uid: String,
    pdf: Option<EncapsulatedPdf>,
    state: State,
    link: Option<RenderLink>,
    /// Page sizes in points, rotation applied.
    page_sizes: Vec<(f32, f32)>,
    textures: HashMap<usize, PageTexture>,
    page_errors: HashMap<usize, String>,
    /// The width pages are rendered at, in physical pixels; 0 until the first
    /// layout.
    render_width: u32,
    /// A new width waiting to hold still for [`WIDTH_SETTLE`].
    width_candidate: Option<(u32, Instant)>,
    /// The last `Want` sent, so it goes out only when it changes.
    last_want: Option<(Vec<usize>, u32)>,
    /// Pages whose textures are kept (visible ±[`KEEP_MARGIN`]).
    keep: Option<RangeInclusive<usize>>,
    /// The topmost visible page, for the `n / N` indicator.
    current_page: usize,
    /// Result of the last *Save PDF…*: message and whether it is an error.
    status: Option<(String, bool)>,
    search: search::Search,
    /// The scroll viewport last frame, in content coordinates: a match already
    /// inside it is not scrolled to.
    last_viewport: Option<egui::Rect>,
}

impl PdfViewer {
    /// Take the document out of a retrieved instance. A missing or empty
    /// document becomes the error state, never a panic.
    pub fn load_object(&mut self, obj: &InMemDicomObject, sop_uid: &str) {
        *self = Self {
            sop_uid: sop_uid.to_owned(),
            ..Self::default()
        };
        match extract_pdf(obj) {
            Ok(pdf) => {
                self.pdf = Some(pdf);
                self.state = State::Opening;
            }
            Err(e) => self.state = State::Error(e),
        }
    }

    pub fn pdf(&self) -> Option<&EncapsulatedPdf> {
        self.pdf.as_ref()
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<PdfViewerAction> {
        self.poll(ui.ctx());
        let ready = matches!(self.state, State::Ready);
        let search_id = egui::Id::unique(("pdf_search", &self.sop_uid));
        // Ctrl+F belongs to the tree when the pointer is over it, so take it
        // only over this tab or from the search field itself.
        let ours = ui.rect_contains_pointer(ui.max_rect()) || ui.memory(|m| m.has_focus(search_id));
        if ready && ours && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
        {
            self.search.open();
        }
        let mut action = None;
        self.header(ui, &mut action);
        if ready
            && self.search.open
            && let Some(link) = &self.link
        {
            self.search.bar(ui, search_id, &link.requests);
        }
        ui.separator();
        match &self.state {
            State::Empty => {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("No document loaded")
                            .italics()
                            .color(Color32::GRAY),
                    );
                });
            }
            State::Error(msg) => {
                let msg = msg.clone();
                let can_open = self.pdf.is_some();
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.label(
                        RichText::new(msg)
                            .color(Color32::from_rgb(200, 80, 80))
                            .strong(),
                    );
                    if can_open {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "The preview cannot show this document. The system PDF viewer \
                                 may still open it, and can ask for a password if it needs one.",
                            )
                            .weak(),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            // Centre the two buttons under the message.
                            let w = 290.0_f32.min(ui.available_width());
                            ui.add_space((ui.available_width() - w).max(0.0) / 2.0);
                            if primary_button(ui, true).clicked() {
                                action = Some(PdfViewerAction::OpenExternally);
                            }
                            if ui.button("Save PDF…").clicked() {
                                self.save_pdf();
                            }
                        });
                    }
                });
            }
            State::Opening => {
                if self.link.is_none()
                    && let Some(pdf) = &self.pdf
                {
                    let (requests, replies) =
                        render::spawn(std::sync::Arc::clone(&pdf.bytes), ui.ctx().clone());
                    self.link = Some(RenderLink { requests, replies });
                }
                crate::ui::tab_strip::show_loading_spinner(ui, "Opening PDF…");
            }
            State::Ready => self.pages(ui, &mut action),
        }
        action
    }

    /// Take the render thread's replies.
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(link) = &self.link else { return };
        let mut evicted = Vec::new();
        while let Ok(reply) = link.replies.try_recv() {
            match reply {
                Reply::Opened(Ok(sizes)) => {
                    self.page_sizes = sizes;
                    self.state = State::Ready;
                }
                Reply::Opened(Err(e)) => self.state = State::Error(e),
                Reply::Page {
                    page,
                    width_px,
                    result: Ok(img),
                } => {
                    if !self.keep.as_ref().is_some_and(|k| k.contains(&page)) {
                        // Scrolled away while it rendered: let the thread know
                        // it is not held, so it renders it again when wanted.
                        evicted.push(page);
                        continue;
                    }
                    let stale = width_px != self.render_width;
                    if stale && self.textures.contains_key(&page) {
                        continue;
                    }
                    let image = egui::ColorImage::from_rgba_premultiplied(
                        [img.width, img.height],
                        &img.rgba_premultiplied,
                    );
                    let texture = ctx.load_texture(
                        format!("pdf_page_{}_{page}", self.sop_uid),
                        image,
                        TextureOptions::LINEAR,
                    );
                    self.textures
                        .insert(page, PageTexture { texture, width_px });
                }
                Reply::Page {
                    page,
                    result: Err(e),
                    ..
                } => {
                    self.page_errors.insert(page, e);
                }
                Reply::Found {
                    seq,
                    matches,
                    has_text,
                } => self.search.found(seq, matches, has_text, self.current_page),
            }
        }
        if !evicted.is_empty() {
            let _ = link.requests.send(Request::Evicted(evicted));
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, action: &mut Option<PdfViewerAction>) {
        let has_pdf = self.pdf.is_some();
        let page_count = match self.state {
            State::Ready => Some(self.page_sizes.len()),
            _ => None,
        };
        let mut save = false;
        ui.horizontal(|ui| {
            if let Some(pdf) = &self.pdf {
                let title = if pdf.title.is_empty() {
                    "Encapsulated PDF"
                } else {
                    pdf.title.as_str()
                };
                ui.label(RichText::new(title).strong().size(15.0));
                if let Some(concept) = &pdf.concept
                    && concept != title
                {
                    ui.label(RichText::new(concept).weak());
                }
                if let Some(n) = page_count {
                    ui.label(if n == 1 {
                        "1 page".to_owned()
                    } else {
                        format!("{n} pages")
                    });
                }
                if pdf.burned_in_annotation == Some(true) {
                    let warn = ui.visuals().warn_fg_color;
                    ui.label(
                        RichText::new(" Burned-in annotation: YES ")
                            .color(warn)
                            .background_color(warn.gamma_multiply(0.15)),
                    )
                    .on_hover_text(
                        "The document identifies the patient in its content. \
                         Attribute de-identification does not remove that.",
                    );
                }
                if !pdf.warnings.is_empty() {
                    ui.label(RichText::new("⚠").color(ui.visuals().warn_fg_color))
                        .on_hover_text(pdf.warnings.join("\n"));
                }
            } else {
                ui.label(RichText::new("Encapsulated PDF").strong().size(15.0));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if primary_button(ui, has_pdf).clicked() {
                    *action = Some(PdfViewerAction::OpenExternally);
                }
                if ui
                    .add_enabled(has_pdf, egui::Button::new("Save PDF…"))
                    .clicked()
                {
                    save = true;
                }
                if let Some(n) = page_count
                    && n > 1
                {
                    ui.label(
                        RichText::new(format!("{} / {n}", self.current_page + 1))
                            .monospace()
                            .weak(),
                    );
                }
            });
        });
        if let Some((msg, is_error)) = &self.status {
            let color = if *is_error {
                Color32::from_rgb(200, 80, 80)
            } else {
                ui.visuals().weak_text_color()
            };
            ui.label(RichText::new(msg).small().color(color));
        }
        if save {
            self.save_pdf();
        }
    }

    fn save_pdf(&mut self) {
        let Some(pdf) = &self.pdf else { return };
        let name = pdf_file_name(pdf, &self.sop_uid);
        let Some(dest) = rfd::FileDialog::new()
            .set_title("Save PDF")
            .set_file_name(&name)
            .add_filter("PDF document", &["pdf"])
            .save_file()
        else {
            return;
        };
        self.status = Some(match std::fs::write(&dest, pdf.bytes.as_slice()) {
            Ok(()) => (
                format!("Saved {} bytes to {}.", pdf.bytes.len(), dest.display()),
                false,
            ),
            Err(e) => (format!("Could not save {}: {e}", dest.display()), true),
        });
    }

    /// The fit-width page column.
    fn pages(&mut self, ui: &mut egui::Ui, action: &mut Option<PdfViewerAction>) {
        let n = self.page_sizes.len();
        if n == 0 {
            return;
        }
        let avail = ui.available_width();
        let disp_w = (avail - 2.0 * SIDE_PAD).max(50.0);
        let target_px =
            ((disp_w * ui.ctx().pixels_per_point()).round() as u32).clamp(1, MAX_RENDER_WIDTH_PX);
        self.settle_width(target_px, ui.ctx());

        let heights: Vec<f32> = self
            .page_sizes
            .iter()
            .map(|&(w, h)| if w > 0.0 { disp_w * h / w } else { disp_w })
            .collect();
        let mut tops = Vec::with_capacity(n);
        let mut y = PAGE_GAP;
        for h in &heights {
            tops.push(y);
            y += h + PAGE_GAP;
        }
        let total = y;
        let bottoms: Vec<f32> = tops.iter().zip(&heights).map(|(t, h)| t + h).collect();
        // Page points → display points, per page.
        let scales: Vec<f32> = self
            .page_sizes
            .iter()
            .map(|&(w, _)| if w > 0.0 { disp_w / w } else { 1.0 })
            .collect();

        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("pdf_viewer_scroll")
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.search.reveal)
            && let Some(m) = self.search.current()
            && let Some(r) = m.rects.first()
            && m.page < n
        {
            let top = tops[m.page] + r.y0 * scales[m.page];
            let bottom = tops[m.page] + r.y1 * scales[m.page];
            let visible = self
                .last_viewport
                .is_some_and(|v| top >= v.min.y && bottom <= v.max.y);
            if !visible {
                // A third of the way down, like most readers place a hit.
                let view_h = ui.available_height();
                scroll = scroll.vertical_scroll_offset((top - view_h / 3.0).max(0.0));
            }
        }

        let textures = &self.textures;
        let page_errors = &self.page_errors;
        let search = &self.search;
        let output = scroll.show_viewport(ui, |ui, viewport| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(avail, total), Sense::click());
            let first = bottoms.partition_point(|&b| b < viewport.min.y).min(n - 1);
            let last = tops
                .partition_point(|&t| t <= viewport.max.y)
                .saturating_sub(1)
                .clamp(first, n - 1);
            // The indicator follows the page that fills the top of the
            // view, not one whose last few points are still showing.
            let current = bottoms
                .partition_point(|&b| b < viewport.min.y + 0.25 * viewport.height())
                .min(n - 1);

            let painter = ui.painter();
            let border = ui.visuals().widgets.noninteractive.bg_stroke.color;
            for i in first..=last {
                let page_rect = egui::Rect::from_min_size(
                    rect.min + Vec2::new(SIDE_PAD, tops[i]),
                    Vec2::new(disp_w, heights[i]),
                );
                painter.rect_stroke(
                    page_rect.expand(1.0),
                    0.0,
                    Stroke::new(1.0, border),
                    egui::StrokeKind::Outside,
                );
                if let Some(tex) = textures.get(&i) {
                    painter.image(
                        tex.texture.id(),
                        page_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    painter.rect_filled(page_rect, 0.0, Color32::WHITE);
                    let (text, color) = match page_errors.get(&i) {
                        Some(e) => (
                            format!("Page {}: {e}", i + 1),
                            Color32::from_rgb(200, 80, 80),
                        ),
                        None => (format!("Rendering page {}…", i + 1), Color32::GRAY),
                    };
                    painter.text(
                        page_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        text,
                        egui::FontId::proportional(13.0),
                        color,
                    );
                }
                let (start, hits) = search.on_page(i);
                for (k, hit) in hits.iter().enumerate() {
                    let is_current = search.is_current(start + k);
                    for r in &hit.rects {
                        let s = scales[i];
                        let hit_rect = egui::Rect::from_min_max(
                            page_rect.min + Vec2::new(r.x0 * s, r.y0 * s),
                            page_rect.min + Vec2::new(r.x1 * s, r.y1 * s),
                        )
                        .expand(1.0);
                        if is_current {
                            painter.rect_filled(hit_rect, 1.0, search::CURRENT_FILL);
                            painter.rect_stroke(
                                hit_rect,
                                1.0,
                                Stroke::new(1.5, search::CURRENT_STROKE),
                                egui::StrokeKind::Outside,
                            );
                        } else {
                            painter.rect_filled(hit_rect, 1.0, search::MATCH_FILL);
                        }
                    }
                }
            }
            (first, last, current, resp.double_clicked(), viewport)
        });
        let (first, last, current, open, viewport) = output.inner;
        self.current_page = current;
        self.last_viewport = Some(viewport);
        if open {
            *action = Some(PdfViewerAction::OpenExternally);
        }
        self.request_pages(first, last);
    }

    /// Keep textures for the visible pages ±[`KEEP_MARGIN`], free the rest,
    /// and ask for the visible pages (then one below) that lack a texture at
    /// the current width.
    fn request_pages(&mut self, first: usize, last: usize) {
        let n = self.page_sizes.len();
        let keep = first.saturating_sub(KEEP_MARGIN)..=(last + KEEP_MARGIN).min(n - 1);
        let evicted: Vec<usize> = self
            .textures
            .keys()
            .copied()
            .filter(|p| !keep.contains(p))
            .collect();
        for p in &evicted {
            self.textures.remove(p);
        }
        self.keep = Some(keep);

        let Some(link) = &self.link else { return };
        if !evicted.is_empty() {
            let _ = link.requests.send(Request::Evicted(evicted));
        }
        if self.render_width == 0 {
            return;
        }
        let wanted: Vec<usize> = (first..=(last + 1).min(n - 1))
            .filter(|p| {
                !self.page_errors.contains_key(p)
                    && self
                        .textures
                        .get(p)
                        .is_none_or(|t| t.width_px != self.render_width)
            })
            .collect();
        let want = (wanted, self.render_width);
        if self.last_want.as_ref() != Some(&want) {
            let _ = link.requests.send(Request::Want {
                pages: want.0.clone(),
                width_px: want.1,
            });
            self.last_want = Some(want);
        }
    }

    /// Adopt a new render width once it has held still for [`WIDTH_SETTLE`];
    /// the first width is adopted at once.
    fn settle_width(&mut self, target: u32, ctx: &egui::Context) {
        if self.render_width == 0 || target == self.render_width {
            self.render_width = target;
            self.width_candidate = None;
            return;
        }
        match self.width_candidate {
            Some((w, since)) if w == target => {
                let held = since.elapsed();
                if held >= WIDTH_SETTLE {
                    self.render_width = target;
                    self.width_candidate = None;
                    // A page that failed at one width may render at another.
                    self.page_errors.clear();
                } else {
                    ctx.request_repaint_after(WIDTH_SETTLE - held);
                }
            }
            _ => {
                self.width_candidate = Some((target, Instant::now()));
                ctx.request_repaint_after(WIDTH_SETTLE);
            }
        }
    }
}

/// *Open in PDF viewer*: the most prominent control on the tab.
fn primary_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    let fill = ui.visuals().selection.bg_fill;
    let text = ui.visuals().selection.stroke.color;
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new("Open in PDF viewer").strong().color(text)).fill(fill),
    )
    .on_hover_text("Open the document in the system's PDF viewer for reading, search and printing.")
}
