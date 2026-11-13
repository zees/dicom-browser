//! The Series Overview panel: a reflowing grid of series cards, newest first,
//! or the same series as a detailed list.
//!
//! Each card shows a thumbnail (or a modality glyph for series that carry no
//! pixel data), the modality and series number, the description, and the
//! date/time and instance count.
//!
//! Three things here are load-bearing:
//!
//! * **Rows are addressed by series UID, never by index.** The grid filters and
//!   sorts, so a position in `state.rows` is not an identity. The texture cache
//!   and the visible set both key on the UID.
//! * **The visible set is an output.** The app forwards it to the thumbnail
//!   queue so the cards on screen are fetched first. The panel itself knows
//!   nothing about workers.
//! * **The chrome is shared with the RT Bundles panel.** The header row, the
//!   control row and the card geometry all come from `ui::overview_common`, so
//!   the two panels cannot drift apart.
//!
//! See `src/doc/plan-31-series-overview.md`.

use std::collections::{HashMap, HashSet};

use egui::{
    Align2, Color32, FontId, Rect, RichText, Sense, TextureHandle, TextureOptions, Ui, Vec2,
};

use crate::backend::Patient;
use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::model::timeline::TimelineScale;
use crate::model::{
    OverviewViewMode, RtBundleState, SeriesOverviewPhase, SeriesOverviewState, SeriesPreviewRow,
    ThumbImage, ThumbState,
};
use crate::ui::overview_common::{
    CARD_GAP, CARD_H, CARD_W, CardColors, LIST_BOX, TextCursor, allocate_list_row, card_box_rect,
    card_colors, card_menu_rect, grid_columns, paint_card_bg, paint_card_menu, show_panel_header,
};
use crate::ui::tree_view::{TreeAction, series_menu, wire_row_menu};

mod registrations;
mod timeline;

/// What the panel asks the app to do once drawing is finished
/// (deferred-mutation convention — nothing is mutated inside the closures).
pub enum SeriesOverviewAction {
    /// Open the REG instance behind a registration link (plan-44). `pi`
    /// indexes the origin browser tab's patients, like a card's tree actions.
    OpenRegistration {
        pi: usize,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
    },
    /// Select this series in the browser tree, loading its study if needed.
    /// Emitted on a single click, and as the fallback for a double click on a
    /// card whose study is not in the tree yet.
    Select {
        study_uid: String,
        series_uid: String,
    },
    /// Re-run this half from scratch: drop the patient's cached thumbnails
    /// and re-query every study in the tab's scope. The escape hatch for a
    /// series edited in place under an unchanged UID, and for an archive that
    /// reports no changes of its own.
    Rescan,
    /// Stop the thumbnail queue.
    Stop,
    /// Restart the thumbnail queue over what is still pending.
    Resume,
    /// A timeline marker was clicked: select that RT bundle (by
    /// `RtBundle::key`) in the RT Bundles half and scroll it into view
    /// (plan-71). Handled by the combined tab, never by the app.
    SelectRtBundle(String),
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
    /// Index of this overview's patient in `patients`, resolved by the caller
    /// each frame (identity match, since the Patient Overview tab is not tied
    /// to any one browser tab's tree). `None` when the patient cannot currently
    /// be found there — card actions that need it degrade gracefully.
    pub pi: Option<usize>,
    /// The other half of the tab, read for the timeline's RT markers
    /// (plan-71). `None` until its run has started.
    pub rt_bundles: Option<&'a RtBundleState>,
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
    /// Patient index the overview is scoped to, for resolving cards. `None`
    /// when it cannot currently be resolved — see `SeriesOverviewPanel::pi`.
    pi: Option<usize>,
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
    /// Upload (or reuse) the texture for one image, keyed by `key` — a series
    /// UID here, a SOP UID in the RT bundle panel.
    pub fn get_or_upload(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        img: &ThumbImage,
    ) -> TextureHandle {
        self.tick += 1;
        let tick = self.tick;
        if let Some((tex, used)) = self.entries.get_mut(key) {
            *used = tick;
            return tex.clone();
        }
        let color =
            egui::ColorImage::from_rgba_unmultiplied([img.w as usize, img.h as usize], &img.rgba);
        let tex = ctx.load_texture(format!("thumb_{key}"), color, TextureOptions::LINEAR);
        self.entries.insert(key.to_owned(), (tex.clone(), tick));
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
        pi,
        rt_bundles,
    } = panel;
    let thumbs_running = *thumbs_running;
    let pi = *pi;
    let rt_bundles = *rt_bundles;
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

    let shown = visible_rows(state);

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
    // The registration highlight lives only while that layout is on screen:
    // the timeline's 🔗 chip sets it together with the layout (below), and
    // the user's next layout change drops it.
    if state.view.view != OverviewViewMode::Registrations {
        state.registration_highlight.clear();
        state.scroll_to_registration_highlight = false;
    }
    // One-shot: consumed whether or not the series is drawn this frame.
    let reg_scroll = std::mem::take(&mut state.scroll_to_registration_highlight);
    // The timeline's clicks, applied once drawing is done.
    let mut out = timeline::TimelineOutput::default();
    let view = &*state;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("series_overview_scroll")
        .show(ui, |ui| match view.view.view {
            OverviewViewMode::Registrations => {
                let highlight = registrations::RegHighlight {
                    uids: &view.registration_highlight,
                    scroll: reg_scroll,
                };
                registrations::show_registration_view(ui, view, &shown, highlight, &mut sink);
            }
            OverviewViewMode::Timeline => {
                timeline::show_timeline_view(ui, view, &shown, rt_bundles, &mut sink, &mut out);
            }
            _ if view.group_by_study => show_grouped(ui, view, &shown, &mut sink),
            _ => show_entries(ui, view, &shown, &mut sink),
        });
    state.timeline_expanded.extend(out.toggles);
    if let Some(uids) = out.show_in_registrations {
        state.view.view = OverviewViewMode::Registrations;
        state.registration_highlight = uids;
        state.scroll_to_registration_highlight = true;
    }
}

/// The rows to draw, in display order.
///
/// Display-only view of the model: neither the filter nor the sort touches
/// `state.rows`, so every side-map stays addressable by UID. Ties break on
/// study UID then series number then UID, so the same patient never shuffles
/// between frames.
fn visible_rows(state: &SeriesOverviewState) -> Vec<usize> {
    let needle = state.view.needle();
    let mut shown: Vec<usize> = state
        .rows
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            r.matches_filter(&needle)
                && (!state.image_only || !matches!(r.thumb, ThumbState::NotApplicable))
        })
        .map(|(i, _)| i)
        .collect();
    shown.sort_by(|&a, &b| {
        let (ra, rb) = (&state.rows[a], &state.rows[b]);
        state
            .view
            .compare(
                (ra.sort_name(), ra.sort_key()),
                (rb.sort_name(), rb.sort_key()),
            )
            .then_with(|| ra.study_instance_uid.cmp(&rb.study_instance_uid))
            .then_with(|| {
                let (na, nb) = (
                    ra.series_number.parse::<i64>().unwrap_or(i64::MAX),
                    rb.series_number.parse::<i64>().unwrap_or(i64::MAX),
                );
                na.cmp(&nb)
            })
            .then_with(|| ra.series_instance_uid.cmp(&rb.series_instance_uid))
    });
    shown
}

fn show_header(
    ui: &mut Ui,
    state: &mut SeriesOverviewState,
    thumbs_running: bool,
    actions: &mut Vec<SeriesOverviewAction>,
) {
    let (done, total) = state.progress();
    let querying = state.phase == SeriesOverviewPhase::QueryingSeries;
    // The registration scan only matters to the view that shows its result.
    let registration_view = state.view.view == OverviewViewMode::Registrations;
    let timeline_view = state.view.view == OverviewViewMode::Timeline;
    // What Auto would pick, so the scale combo can say so.
    let timeline_auto = timeline_view.then(|| timeline::scale_summary(state));
    let reg = &state.registrations;
    let reg_scanning = registration_view && reg.scanning;
    let reg_problems: Vec<String> = if registration_view {
        reg.unusable
            .iter()
            .map(|(sop, why)| format!("{sop}: {why}"))
            .chain(reg.failures.iter().cloned())
            .collect()
    } else {
        Vec::new()
    };
    let view = &mut state.view;
    let image_only = &mut state.image_only;
    let group_by_study = &mut state.group_by_study;
    let timeline_scale = &mut state.timeline_scale;
    let leading = |ui: &mut Ui| {
        ui.separator();
        ui.checkbox(image_only, "Images only")
            .on_hover_text("Hide series that carry no pixel data (RTSTRUCT, RTPLAN, SR, …)");
        ui.add_enabled(
            !registration_view && !timeline_view,
            egui::Checkbox::new(group_by_study, "Group by study"),
        )
        .on_disabled_hover_text(if timeline_view {
            "The timeline already shows one entry per study"
        } else {
            "Registration trees can span studies, so they are not grouped"
        });
        if let Some(auto) = &timeline_auto {
            let text = |s: TimelineScale| match s {
                TimelineScale::Auto => format!("Auto ({auto})"),
                TimelineScale::Fixed(d) => d.label().to_owned(),
            };
            egui::ComboBox::from_id_salt("series_timeline_scale")
                .selected_text(text(*timeline_scale))
                .show_ui(ui, |ui| {
                    for s in TimelineScale::ALL {
                        ui.selectable_value(timeline_scale, s, text(s));
                    }
                })
                .response
                .on_hover_text(
                    "How much each study shows. Auto decides from how many studies there are \
                     and how far apart they lie.\nThe timeline is always ordered by date; the \
                     sort arrow puts the newest or the oldest on top.",
                );
        }
    };
    show_panel_header(ui, view, true, leading, |ui| {
        // Right-to-left layout: written in the order they appear from the
        // right edge inwards. The ↻ leads, so it sits at the same right edge
        // as the RT Bundles panel's.
        if ui
            .add_enabled(!querying, egui::Button::new("↻").small())
            .on_hover_text("Rescan: re-query every study and re-render every thumbnail")
            .on_disabled_hover_text("A scan is already running")
            .clicked()
        {
            actions.push(SeriesOverviewAction::Rescan);
        }
        if querying {
            ui.spinner();
        }
        // Only while thumbnails are still outstanding: the count itself is not
        // printed (the cards show their own progress), so a finished pool has
        // nothing left to say here.
        if total > 0 && done < total {
            if thumbs_running {
                if ui
                    .small_button("Stop")
                    .on_hover_text(format!(
                        "Stop fetching thumbnails; what is already loaded is kept \
                         ({done} / {total} so far)"
                    ))
                    .clicked()
                {
                    actions.push(SeriesOverviewAction::Stop);
                }
                ui.spinner();
            } else if ui
                .small_button("Resume")
                .on_hover_text(format!(
                    "Fetch the remaining thumbnails ({} of {total} still missing)",
                    total - done
                ))
                .clicked()
            {
                actions.push(SeriesOverviewAction::Resume);
            }
        }
        if !reg_problems.is_empty() {
            ui.label(
                RichText::new(format!("⚠ {} registration problem(s)", reg_problems.len()))
                    .color(ui.visuals().warn_fg_color),
            )
            .on_hover_text(reg_problems.join("\n"));
        }
        if reg_scanning {
            ui.spinner();
            ui.label(RichText::new("reading registrations").color(Color32::GRAY));
        }
    });
}

fn show_grouped(
    ui: &mut Ui,
    state: &SeriesOverviewState,
    shown: &[usize],
    sink: &mut CardSink<'_>,
) {
    // `shown` is already in display order, so studies appear in that order too
    // and each group keeps its internal order.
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
        show_entries(ui, state, members, sink);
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

/// Draw `shown` in whichever layout the view options ask for.
fn show_entries(
    ui: &mut Ui,
    state: &SeriesOverviewState,
    shown: &[usize],
    sink: &mut CardSink<'_>,
) {
    match state.view.view {
        // The registration and timeline views draw their own layouts; the
        // registration view calls `show_grid` for the series outside every tree.
        OverviewViewMode::Grid | OverviewViewMode::Registrations | OverviewViewMode::Timeline => {
            show_grid(ui, state, shown, sink)
        }
        OverviewViewMode::List => {
            for &i in shown {
                show_list_row(ui, &state.rows[i], sink);
                ui.add_space(2.0);
            }
        }
    }
}

fn show_grid(ui: &mut Ui, state: &SeriesOverviewState, shown: &[usize], sink: &mut CardSink<'_>) {
    let cols = grid_columns(ui);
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
    let patient = sink.patients.get(sink.pi?)?;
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

/// Paint a row's thumbnail (or its stand-in) into `box_rect`.
///
/// `glyph` scales the placeholder text so the small list box and the big card
/// box both look deliberate.
fn paint_thumb(
    ui: &Ui,
    box_rect: Rect,
    row: &SeriesPreviewRow,
    sink: &mut CardSink<'_>,
    c: &CardColors,
    glyph: f32,
) {
    ui.painter().rect_filled(box_rect, 3.0, c.box_bg);
    let edge = box_rect.width();
    match &row.thumb {
        ThumbState::Ready(img) => {
            let tex = sink
                .textures
                .get_or_upload(ui.ctx(), &row.series_instance_uid, img);
            // Fit the image inside the box, preserving its aspect.
            let scale = (edge / img.w as f32).min(edge / img.h as f32);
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
                FontId::proportional(glyph),
                c.weak,
            );
        }
        ThumbState::Loading => {
            ui.painter().text(
                box_rect.center(),
                Align2::CENTER_CENTER,
                "…",
                FontId::proportional(glyph * 0.85),
                c.weak,
            );
        }
        ThumbState::Pending => {
            ui.painter().text(
                box_rect.center(),
                Align2::CENTER_CENTER,
                "·",
                FontId::proportional(glyph * 0.85),
                c.weak,
            );
        }
        ThumbState::Failed(_) => {
            ui.painter().text(
                box_rect.center(),
                Align2::CENTER_CENTER,
                "⚠",
                FontId::proportional(glyph * 0.85),
                c.warn,
            );
        }
    }
}

/// The head line of a card or row: modality and series number.
fn head_line(row: &SeriesPreviewRow) -> String {
    if row.series_number.trim().is_empty() {
        row.modality.clone()
    } else {
        format!("{} · #{}", row.modality, row.series_number.trim())
    }
}

fn description_line(row: &SeriesPreviewRow) -> String {
    if row.series_description.trim().is_empty() {
        "(no description)".to_owned()
    } else {
        row.series_description.trim().to_owned()
    }
}

fn count_line(row: &SeriesPreviewRow) -> Option<String> {
    row.instance_count
        .map(|n| format!("{n} image{}", if n == 1 { "" } else { "s" }))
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

    let hovered = resp.hovered();
    let c = card_colors(ui, hovered);
    paint_card_bg(ui, rect, hovered, &c);

    let box_rect = card_box_rect(rect);
    paint_thumb(ui, box_rect, row, sink, &c, 24.0);

    // ── Text lines ──────────────────────────────────────────────────────────
    let mut text = TextCursor::new(rect.left() + 8.0, box_rect.bottom() + 5.0, CARD_W - 16.0);
    text.line(ui, head_line(row), FontId::proportional(12.0), c.strong);
    text.line(
        ui,
        description_line(row),
        FontId::proportional(12.0),
        c.normal,
    );
    text.line(
        ui,
        format_dicom_datetime(&row.series_date, &row.series_time),
        FontId::proportional(11.0),
        c.weak,
    );
    if let Some(count) = count_line(row) {
        text.line(ui, count, FontId::proportional(11.0), c.weak);
    }

    finish_row(ui, rect, resp, row, sink, &c);
}

/// One detailed list row: the same content as a card, laid out horizontally so
/// a narrow panel still shows every field.
///
/// Returns the row's rect — allocated even when scrolled out of view — which
/// the registration view draws its connectors from.
fn show_list_row(ui: &mut Ui, row: &SeriesPreviewRow, sink: &mut CardSink<'_>) -> Rect {
    let (rect, resp) = allocate_list_row(ui);
    if !ui.is_rect_visible(rect) {
        return rect;
    }
    sink.visible.insert(row.series_instance_uid.clone());

    let hovered = resp.hovered();
    let c = card_colors(ui, hovered);
    paint_card_bg(ui, rect, hovered, &c);

    let box_rect = Rect::from_min_size(
        rect.min + Vec2::splat(6.0),
        Vec2::splat(LIST_BOX.min(rect.height() - 12.0)),
    );
    paint_thumb(ui, box_rect, row, sink, &c, 16.0);

    // Text starts right of the box and stops short of the ⋮ corner.
    let left = box_rect.right() + 8.0;
    let width = (rect.right() - 8.0 - left).max(40.0);
    let mut text = TextCursor::new(left, rect.top() + 6.0, width);
    let head = match count_line(row) {
        Some(count) => format!("{}  ·  {count}", head_line(row)),
        None => head_line(row),
    };
    text.line(ui, head, FontId::proportional(12.0), c.strong);
    text.line(
        ui,
        description_line(row),
        FontId::proportional(12.0),
        c.normal,
    );
    text.line(
        ui,
        format_dicom_datetime(&row.series_date, &row.series_time),
        FontId::proportional(11.0),
        c.weak,
    );

    finish_row(ui, rect, resp, row, sink, &c);
    rect
}

/// A double click on a series: the generic "open this series" action. An image
/// stack becomes an MPR volume, and every other modality is routed to its own
/// viewer (or refused) by the same dispatcher the tree uses. Falls back to
/// selecting it while its study is not in the tree yet.
fn open_series(sink: &mut CardSink<'_>, row: &SeriesPreviewRow) {
    match (sink.pi, resolve(sink, row)) {
        (Some(pi), Some((si, ri))) => sink.tree_actions.push(TreeAction::ViewSeries(pi, si, ri)),
        _ => select_series(sink, row),
    }
}

/// A single click on a series: select it in the browser tree.
fn select_series(sink: &mut CardSink<'_>, row: &SeriesPreviewRow) {
    sink.actions.push(SeriesOverviewAction::Select {
        study_uid: row.study_instance_uid.clone(),
        series_uid: row.series_instance_uid.clone(),
    });
}

/// The ⋮ menu, the click handling and the hover card — identical for a grid
/// card and a list row, so neither layout can grow its own behaviour.
fn finish_row(
    ui: &mut Ui,
    rect: Rect,
    resp: egui::Response,
    row: &SeriesPreviewRow,
    sink: &mut CardSink<'_>,
    c: &CardColors,
) {
    // Same body as the tree's series row menu, wired through the same helper,
    // so the two routes onto it cannot drift apart. Both need the series to be
    // in the tree — which the overview's own query fills in, see
    // `fill_tree_series`.
    let resolved = resolve(sink, row);
    let menu_rect = card_menu_rect(rect);
    let menu_resp = ui.interact(
        menu_rect,
        ui.scope_id()
            .with(("series_card_menu", &row.series_instance_uid)),
        Sense::click(),
    );
    paint_card_menu(ui, menu_rect, resp.hovered(), &menu_resp, c);
    let menu_resp = menu_resp.on_hover_text("More actions (or right-click the card)");

    {
        // `resolved` is only `Some` when `sink.pi` resolved too — see `resolve`.
        let (patients, has_delete) = (sink.patients, sink.has_delete_backend);
        let tree_actions = &mut *sink.tree_actions;
        let body = |ui: &mut Ui| match (sink.pi, resolved) {
            (Some(pi), Some((si, ri))) => {
                let series = &patients[pi].studies[si].series[ri];
                series_menu(ui, tree_actions, pi, si, ri, series, has_delete);
            }
            _ => {
                ui.add_enabled(false, egui::Button::new("Series not loaded yet"));
            }
        };
        wire_row_menu(&resp, &menu_resp, body);
    }

    // ── Interaction ─────────────────────────────────────────────────────────
    if resp.double_clicked() {
        open_series(sink, row);
    } else if resp.clicked() && !menu_resp.clicked() {
        select_series(sink, row);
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
    use crate::model::{OverviewSort, SeriesOverviewState};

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

    fn dated_row(uid: &str, desc: &str, date: &str) -> SeriesPreviewRow {
        let mut r = row("", "");
        r.series_instance_uid = uid.to_owned();
        r.series_description = desc.to_owned();
        r.series_date = date.to_owned();
        r
    }

    fn state_with(rows: Vec<SeriesPreviewRow>) -> SeriesOverviewState {
        let mut st = SeriesOverviewState::new(1);
        st.rows = rows;
        st.image_only = false;
        st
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

    #[test]
    fn the_default_view_is_still_newest_first() {
        let st = state_with(vec![
            dated_row("a", "old", "20200101"),
            dated_row("b", "new", "20260312"),
        ]);
        assert_eq!(visible_rows(&st), vec![1, 0]);
    }

    #[test]
    fn sorting_is_display_only_and_reversible() {
        let mut st = state_with(vec![
            dated_row("a", "Zebra", "20200101"),
            dated_row("b", "Apple", "20260312"),
        ]);
        st.view.sort = OverviewSort::Name;
        st.view.descending = false;
        assert_eq!(visible_rows(&st), vec![1, 0], "A → Z");
        st.view.descending = true;
        assert_eq!(visible_rows(&st), vec![0, 1], "Z → A");
        st.view.sort = OverviewSort::Date;
        st.view.descending = false;
        assert_eq!(visible_rows(&st), vec![0, 1], "oldest first");
        // The model itself never moved.
        assert_eq!(st.rows[0].series_instance_uid, "a");
        assert_eq!(st.rows[1].series_instance_uid, "b");
    }

    #[test]
    fn the_filter_narrows_the_display_without_touching_the_rows() {
        let mut st = state_with(vec![
            dated_row("a", "Thorax nativ", "20200101"),
            dated_row("b", "Abdomen", "20260312"),
        ]);
        st.view.filter = "thorax".to_owned();
        assert_eq!(visible_rows(&st), vec![0]);
        assert_eq!(st.rows.len(), 2);
    }
}
