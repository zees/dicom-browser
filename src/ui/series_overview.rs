//! The Series Overview panel: a reflowing grid of series cards, newest first.
//!
//! Each card shows a thumbnail (or a modality glyph for series that carry no
//! pixel data), the modality and series number, the description, and the
//! date/time and instance count.
//!
//! Two things here are load-bearing:
//!
//! * **Rows are addressed by series UID, never by index.** The grid filters and
//!   the model sorts, so a position in `state.rows` is not an identity. The
//!   texture cache and the visible set both key on the UID.
//! * **The visible set is an output.** The app forwards it to the thumbnail
//!   queue so the cards on screen are fetched first. The panel itself knows
//!   nothing about workers.
//!
//! See `src/doc/plan-31-series-overview.md`.

use std::collections::{HashMap, HashSet};

use egui::{
    Align2, Color32, FontId, Rect, RichText, Sense, TextureHandle, TextureOptions, Ui, Vec2,
};

use crate::backend::Patient;
use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::model::{
    SeriesOverviewPhase, SeriesOverviewState, SeriesPreviewRow, ThumbImage, ThumbState,
};
use crate::ui::tree_view::{TreeAction, series_menu, wire_row_menu};

/// Edge of the thumbnail box inside a card.
const THUMB_BOX: f32 = 128.0;
/// Card width — the thumbnail box plus a little breathing room each side.
const CARD_W: f32 = THUMB_BOX + 16.0;
/// Card height: thumbnail box plus four text lines.
const CARD_H: f32 = THUMB_BOX + 74.0;
const CARD_GAP: f32 = 8.0;
/// Hit area of the ⋮ button in the card's lower-right corner.
const CARD_MENU_SIZE: f32 = 16.0;

/// What the panel asks the app to do once drawing is finished
/// (deferred-mutation convention — nothing is mutated inside the closures).
pub enum SeriesOverviewAction {
    /// Select this series in the browser tree, loading its study if needed.
    /// Emitted on a single click, and as the fallback for a double click on a
    /// card whose study is not in the tree yet.
    Select {
        study_uid: String,
        series_uid: String,
    },
    /// Stop the thumbnail queue.
    Stop,
    /// Restart the thumbnail queue over what is still pending.
    Resume,
}

/// Everything the panel needs, assembled by the caller each frame.
pub struct SeriesOverviewPanel<'a> {
    pub state: Option<&'a mut SeriesOverviewState>,
    pub textures: &'a mut ThumbTextureCache,
    /// Output: the series currently on screen, forwarded to the thumbnail
    /// queue so visible cards jump the line.
    pub visible: &'a mut HashSet<String>,
    pub actions: &'a mut Vec<SeriesOverviewAction>,
    /// The browser tree's patients, so a card can resolve its series to the
    /// `(pi, si, ri)` the shared series menu addresses by.
    pub patients: &'a [Patient],
    /// Tree actions raised by a card's ⋮ menu or double click — the very same
    /// `TreeAction`s the tree's own series menu raises.
    pub tree_actions: &'a mut Vec<TreeAction>,
    pub has_delete_backend: bool,
    /// Whether a thumbnail pool is currently running.
    pub thumbs_running: bool,
}

/// The card renderers' side of the panel, split off from `state` so the two can
/// be borrowed independently while drawing.
struct CardSink<'a> {
    textures: &'a mut ThumbTextureCache,
    visible: &'a mut HashSet<String>,
    actions: &'a mut Vec<SeriesOverviewAction>,
    patients: &'a [Patient],
    tree_actions: &'a mut Vec<TreeAction>,
    has_delete_backend: bool,
    /// Patient index the overview is scoped to, for resolving cards.
    pi: usize,
}

// ---------------------------------------------------------------------------
// Texture cache
// ---------------------------------------------------------------------------

/// Bounded cache of thumbnail textures, keyed by series UID.
///
/// A 128² RGBA texture is ~64 KB of GPU memory; a patient with 500 series would
/// be 32 MB if every card kept one. Only cards that have actually been on
/// screen get a texture, and the least-recently-used are dropped past the cap.
pub struct ThumbTextureCache {
    entries: HashMap<String, (TextureHandle, u64)>,
    tick: u64,
    cap: usize,
}

impl Default for ThumbTextureCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            tick: 0,
            cap: 300,
        }
    }
}

impl ThumbTextureCache {
    fn get_or_upload(
        &mut self,
        ctx: &egui::Context,
        series_uid: &str,
        img: &ThumbImage,
    ) -> TextureHandle {
        self.tick += 1;
        let tick = self.tick;
        if let Some((tex, used)) = self.entries.get_mut(series_uid) {
            *used = tick;
            return tex.clone();
        }
        let color =
            egui::ColorImage::from_rgba_unmultiplied([img.w as usize, img.h as usize], &img.rgba);
        let tex = ctx.load_texture(
            format!("series_thumb_{series_uid}"),
            color,
            TextureOptions::LINEAR,
        );
        self.entries
            .insert(series_uid.to_owned(), (tex.clone(), tick));
        self.evict_if_needed();
        tex
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() > self.cap {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k.clone())
            else {
                return;
            };
            self.entries.remove(&oldest);
        }
    }

    /// Drop every texture — on closing the tab or re-scoping the overview.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

// ---------------------------------------------------------------------------
// Panel
// ---------------------------------------------------------------------------

pub fn show_series_overview(ui: &mut Ui, panel: &mut SeriesOverviewPanel<'_>) {
    let SeriesOverviewPanel {
        state,
        textures,
        visible,
        actions,
        patients,
        tree_actions,
        has_delete_backend,
        thumbs_running,
    } = panel;
    let thumbs_running = *thumbs_running;
    let pi = state.as_deref().map(|s| s.pi).unwrap_or(0);
    let mut sink = CardSink {
        textures,
        visible,
        actions,
        patients,
        tree_actions,
        has_delete_backend: *has_delete_backend,
        pi,
    };
    let Some(state) = state.as_deref_mut() else {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("No series overview loaded")
                    .italics()
                    .color(Color32::GRAY),
            );
        });
        return;
    };

    show_header(ui, state, thumbs_running, sink.actions);
    ui.separator();

    if state.phase == SeriesOverviewPhase::Failed {
        let msg = state
            .error
            .clone()
            .unwrap_or_else(|| "The series query failed.".to_owned());
        ui.centered_and_justified(|ui| {
            ui.label(RichText::new(msg).color(ui.visuals().error_fg_color));
        });
        return;
    }

    let needle = state.filter.to_lowercase();
    // Display-only view of the model: filtering here never touches `state.rows`,
    // so every side-map stays addressable by UID.
    let shown: Vec<usize> = state
        .rows
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            r.matches_filter(&needle)
                && (!state.image_only || !matches!(r.thumb, ThumbState::NotApplicable))
        })
        .map(|(i, _)| i)
        .collect();

    if shown.is_empty() {
        let msg = if state.phase == SeriesOverviewPhase::QueryingSeries {
            "Querying series…"
        } else if state.rows.is_empty() {
            "No series in this scope."
        } else {
            "No series match the filter."
        };
        ui.centered_and_justified(|ui| {
            ui.label(RichText::new(msg).italics().color(Color32::GRAY));
        });
        return;
    }

    sink.visible.clear();
    let state = &*state;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("series_overview_scroll")
        .show(ui, |ui| {
            if state.group_by_study {
                show_grouped(ui, state, &shown, &mut sink);
            } else {
                show_grid(ui, state, &shown, &mut sink);
            }
        });
}

fn show_header(
    ui: &mut Ui,
    state: &mut SeriesOverviewState,
    thumbs_running: bool,
    actions: &mut Vec<SeriesOverviewAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(&state.scope_label).strong());
        let (done, total) = state.progress();
        if total > 0 {
            if done < total {
                ui.label(
                    RichText::new(format!("· {done} / {total} thumbnails")).color(Color32::GRAY),
                );
                if thumbs_running {
                    ui.spinner();
                    if ui
                        .small_button("Stop")
                        .on_hover_text("Stop fetching thumbnails; what is already loaded is kept")
                        .clicked()
                    {
                        actions.push(SeriesOverviewAction::Stop);
                    }
                } else if ui
                    .small_button("Resume")
                    .on_hover_text("Fetch the remaining thumbnails")
                    .clicked()
                {
                    actions.push(SeriesOverviewAction::Resume);
                }
            } else {
                ui.label(RichText::new(format!("· {total} thumbnails")).color(Color32::GRAY));
            }
        }
        if state.phase == SeriesOverviewPhase::QueryingSeries {
            ui.spinner();
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.filter)
                .hint_text("Filter…")
                .desired_width(120.0),
        );
        ui.checkbox(&mut state.image_only, "Images only")
            .on_hover_text("Hide series that carry no pixel data (RTSTRUCT, RTPLAN, SR, …)");
        ui.checkbox(&mut state.group_by_study, "Group by study");
    });
}

fn show_grouped(
    ui: &mut Ui,
    state: &SeriesOverviewState,
    shown: &[usize],
    sink: &mut CardSink<'_>,
) {
    // `shown` is already newest-first, so studies appear newest-first too and
    // each group keeps its internal order.
    let mut order: Vec<&str> = Vec::new();
    let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
    for &i in shown {
        let key = state.rows[i].study_instance_uid.as_str();
        if !groups.contains_key(key) {
            order.push(key);
        }
        groups.entry(key).or_default().push(i);
    }
    for study_uid in order {
        let members = &groups[study_uid];
        let first = &state.rows[members[0]];
        ui.add_space(4.0);
        ui.label(RichText::new(study_heading(first)).strong())
            .on_hover_text(study_uid);
        show_grid(ui, state, members, sink);
        ui.add_space(6.0);
    }
}

/// Heading for a "Group by study" section.
///
/// Study Description is the name a person recognises, so it leads; the study
/// date qualifies it, since a patient often has several studies with the same
/// description. Each part is dropped when absent rather than shown as an empty
/// separator, and a study carrying neither says so plainly — the UID is on the
/// heading's tooltip for when it is genuinely needed.
fn study_heading(row: &SeriesPreviewRow) -> String {
    let desc = row.study_description.trim();
    let date = format_dicom_datetime(&row.study_date, "");
    match (desc.is_empty(), date.is_empty()) {
        (false, false) => format!("{desc} · {date}"),
        (false, true) => desc.to_owned(),
        (true, false) => date,
        (true, true) => "Study without description or date".to_owned(),
    }
}

fn show_grid(ui: &mut Ui, state: &SeriesOverviewState, shown: &[usize], sink: &mut CardSink<'_>) {
    let avail = ui.available_width().max(CARD_W);
    let cols = (((avail + CARD_GAP) / (CARD_W + CARD_GAP)).floor() as usize).max(1);

    for chunk in shown.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(CARD_GAP);
            for &i in chunk {
                show_card(ui, &state.rows[i], sink);
            }
        });
        ui.add_space(CARD_GAP);
    }
}

/// Resolve a card to the `(study index, series index)` the tree addresses by.
///
/// `None` while the card's study has not been filled into the tree — only
/// possible for a row painted from the cache before its study's live query has
/// come back, since that query is what fills the tree.
fn resolve(sink: &CardSink<'_>, row: &SeriesPreviewRow) -> Option<(usize, usize)> {
    let patient = sink.patients.get(sink.pi)?;
    let si = patient
        .studies
        .iter()
        .position(|st| st.study_instance_uid == row.study_instance_uid)?;
    let ri = patient.studies[si]
        .series
        .iter()
        .position(|se| se.series_instance_uid == row.series_instance_uid)?;
    Some((si, ri))
}

fn show_card(ui: &mut Ui, row: &SeriesPreviewRow, sink: &mut CardSink<'_>) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(CARD_W, CARD_H), Sense::click());

    // Everything below is skipped for cards scrolled out of view: no texture
    // upload, no text layout, and — importantly — no claim on the thumbnail
    // queue's attention.
    if !ui.is_rect_visible(rect) {
        return;
    }
    sink.visible.insert(row.series_instance_uid.clone());

    // Colours are copied out rather than held as a borrow of `ui`: the text
    // helper below needs `ui` mutably.
    let hovered = resp.hovered();
    let (bg, hover_stroke, extreme_bg, weak, strong, normal, warn) = {
        let v = ui.visuals();
        (
            if hovered {
                v.widgets.hovered.bg_fill
            } else {
                v.faint_bg_color
            },
            v.widgets.hovered.bg_stroke,
            v.extreme_bg_color,
            v.weak_text_color(),
            v.strong_text_color(),
            v.text_color(),
            v.warn_fg_color,
        )
    };
    ui.painter().rect_filled(rect, 4.0, bg);
    if hovered {
        ui.painter()
            .rect_stroke(rect, 4.0, hover_stroke, egui::StrokeKind::Inside);
    }

    // ── Thumbnail box ───────────────────────────────────────────────────────
    let box_rect = Rect::from_min_size(
        rect.min + Vec2::new((CARD_W - THUMB_BOX) / 2.0, 6.0),
        Vec2::splat(THUMB_BOX),
    );
    ui.painter().rect_filled(box_rect, 3.0, extreme_bg);

    match &row.thumb {
        ThumbState::Ready(img) => {
            let tex = sink
                .textures
                .get_or_upload(ui.ctx(), &row.series_instance_uid, img);
            // Fit the image inside the box, preserving its aspect.
            let scale = (THUMB_BOX / img.w as f32).min(THUMB_BOX / img.h as f32);
            let size = Vec2::new(img.w as f32 * scale, img.h as f32 * scale);
            let img_rect = Rect::from_center_size(box_rect.center(), size);
            ui.painter().image(
                tex.id(),
                img_rect,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        ThumbState::NotApplicable => {
            // No pixel data to show: name the modality instead of pretending
            // an image failed to load.
            ui.painter().text(
                box_rect.center(),
                Align2::CENTER_CENTER,
                if row.modality.is_empty() {
                    "?"
                } else {
                    &row.modality
                },
                FontId::proportional(24.0),
                weak,
            );
        }
        ThumbState::Loading => {
            ui.painter().text(
                box_rect.center(),
                Align2::CENTER_CENTER,
                "…",
                FontId::proportional(20.0),
                weak,
            );
        }
        ThumbState::Pending => {
            ui.painter().text(
                box_rect.center(),
                Align2::CENTER_CENTER,
                "·",
                FontId::proportional(20.0),
                weak,
            );
        }
        ThumbState::Failed(_) => {
            ui.painter().text(
                box_rect.center(),
                Align2::CENTER_CENTER,
                "⚠",
                FontId::proportional(20.0),
                warn,
            );
        }
    }

    // ── Text lines ──────────────────────────────────────────────────────────
    let mut y = box_rect.bottom() + 5.0;
    let left = rect.left() + 8.0;
    let text_w = CARD_W - 16.0;
    let line = |ui: &mut Ui, y: &mut f32, text: String, font: FontId, color: Color32| {
        let mut job = egui::text::LayoutJob::single_section(
            text,
            egui::text::TextFormat::simple(font, color),
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
        let galley = ui.painter().layout_job(job);
        let h = galley.size().y;
        ui.painter().galley(egui::pos2(left, *y), galley, color);
        *y += h + 1.0;
    };

    let head = if row.series_number.trim().is_empty() {
        row.modality.clone()
    } else {
        format!("{} · #{}", row.modality, row.series_number.trim())
    };
    line(ui, &mut y, head, FontId::proportional(12.0), strong);
    line(
        ui,
        &mut y,
        if row.series_description.trim().is_empty() {
            "(no description)".to_owned()
        } else {
            row.series_description.trim().to_owned()
        },
        FontId::proportional(12.0),
        normal,
    );
    line(
        ui,
        &mut y,
        format_dicom_datetime(&row.series_date, &row.series_time),
        FontId::proportional(11.0),
        weak,
    );
    if let Some(n) = row.instance_count {
        line(
            ui,
            &mut y,
            format!("{n} image{}", if n == 1 { "" } else { "s" }),
            FontId::proportional(11.0),
            weak,
        );
    }

    // ── ⋮ menu ──────────────────────────────────────────────────────────────
    //
    // Same body as the tree's series row menu, wired through the same helper,
    // so the two routes onto it cannot drift apart. Both need the series to be
    // in the tree — which the overview's own query fills in, see
    // `fill_tree_series`.
    let resolved = resolve(sink, row);
    let menu_rect = Rect::from_min_size(
        egui::pos2(
            rect.right() - CARD_MENU_SIZE - 3.0,
            rect.bottom() - CARD_MENU_SIZE - 3.0,
        ),
        Vec2::splat(CARD_MENU_SIZE),
    );
    let menu_resp = ui.interact(
        menu_rect,
        ui.id().with(("series_card_menu", &row.series_instance_uid)),
        Sense::click(),
    );
    let menu_open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&menu_resp));
    if hovered || menu_resp.hovered() || menu_open {
        let hot = menu_resp.hovered() || menu_open;
        let color = if hot { strong } else { weak };
        let hover_bg = menu_resp
            .hovered()
            .then(|| ui.visuals().widgets.hovered.weak_bg_fill);
        crate::ui::tab_strip::paint_kebab(ui, menu_rect, color, hover_bg);
    }
    let menu_resp = menu_resp.on_hover_text("More actions (or right-click the card)");

    {
        let (pi, patients, has_delete) = (sink.pi, sink.patients, sink.has_delete_backend);
        let tree_actions = &mut *sink.tree_actions;
        let body = |ui: &mut Ui| match resolved {
            Some((si, ri)) => {
                let series = &patients[pi].studies[si].series[ri];
                series_menu(ui, tree_actions, pi, si, ri, series, has_delete);
            }
            None => {
                ui.add_enabled(false, egui::Button::new("Series not loaded yet"));
            }
        };
        wire_row_menu(&resp, &menu_resp, body);
    }

    // ── Interaction ─────────────────────────────────────────────────────────
    if resp.double_clicked() {
        // The generic "open this series" action: an image stack becomes an MPR
        // volume, and every other modality is routed to its own viewer (or
        // refused) by the same dispatcher the tree uses.
        match resolved {
            Some((si, ri)) => sink
                .tree_actions
                .push(TreeAction::ViewSeries(sink.pi, si, ri)),
            None => sink.actions.push(SeriesOverviewAction::Select {
                study_uid: row.study_instance_uid.clone(),
                series_uid: row.series_instance_uid.clone(),
            }),
        }
    } else if resp.clicked() && !menu_resp.clicked() {
        sink.actions.push(SeriesOverviewAction::Select {
            study_uid: row.study_instance_uid.clone(),
            series_uid: row.series_instance_uid.clone(),
        });
    }

    let _ = resp.on_hover_ui(|ui| {
        ui.label(RichText::new(&row.series_description).strong());
        ui.label(format!("Modality: {}", row.modality));
        ui.label(format!(
            "Date: {}",
            format_dicom_datetime(&row.series_date, &row.series_time)
        ));
        if let Some(n) = row.instance_count {
            ui.label(format!("Instances: {n}"));
        }
        if let ThumbState::Failed(msg) = &row.thumb {
            ui.label(RichText::new(msg).color(ui.visuals().warn_fg_color));
        }
        if !row.thumb_sop_uid.is_empty() {
            ui.label(
                RichText::new(format!("Preview from {}", row.thumb_sop_uid))
                    .small()
                    .weak(),
            );
        }
        ui.label(RichText::new(&row.series_instance_uid).small().weak());
        ui.label(
            RichText::new("Double-click to open · ⋮ for more actions")
                .small()
                .weak(),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(study_description: &str, study_date: &str) -> SeriesPreviewRow {
        SeriesPreviewRow {
            series_instance_uid: "S1".to_owned(),
            study_instance_uid: "ST1".to_owned(),
            study_description: study_description.to_owned(),
            modality: "CT".to_owned(),
            series_number: "1".to_owned(),
            series_description: String::new(),
            series_date: String::new(),
            series_time: String::new(),
            study_date: study_date.to_owned(),
            instance_count: None,
            thumb_sop_uid: String::new(),
            thumb: ThumbState::Pending,
        }
    }

    #[test]
    fn study_heading_leads_with_the_description() {
        assert_eq!(
            study_heading(&row("CT Thorax", "20260312")),
            "CT Thorax · 12.03.2026"
        );
    }

    #[test]
    fn study_heading_drops_a_missing_half_rather_than_leaving_a_separator() {
        assert_eq!(study_heading(&row("CT Thorax", "")), "CT Thorax");
        assert_eq!(study_heading(&row("", "20260312")), "12.03.2026");
        assert_eq!(study_heading(&row("   ", "20260312")), "12.03.2026");
    }

    #[test]
    fn study_heading_never_reads_as_a_placeholder() {
        // The old fallback was "(study)", which told the reader nothing.
        let heading = study_heading(&row("", ""));
        assert!(!heading.contains('('), "{heading}");
        assert!(heading.contains("Study"), "{heading}");
    }
}
