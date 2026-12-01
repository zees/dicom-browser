//! The Series Overview's timeline view (plan-71): one entry per study on a
//! vertical time axis, newest on top, with the patient's RT bundles as markers.
//!
//! The layout is `model::timeline`; this module only paints it. The density —
//! studies expanded to their series, a thumbnail strip each, or one line each
//! — is the header combo's. The axis is not to scale — every gap takes the
//! same room, and a pause that stands out from the rhythm is an axis break.
//! Only New Year is ticked: every entry shows its date and every gap its
//! length. An expanded study is the ☰ list's rows, so its series click,
//! double-click and ⋮ exactly like a row.
//!
//! A study that takes part in a registration wears a 🔗 chip: its tooltip
//! lists the registered series with how far apart in time they lie, a click
//! unfolds the study's own registrations right under the entry — its series
//! and their direct partners, drawn as the 🔗 layout draws a group, with this
//! study's series outlined — and its context menu jumps to the 🔗 layout,
//! where the whole connected group is.

use std::collections::{HashMap, HashSet};

use egui::{Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::model::timeline::{
    AxisLayout, Density, ItemKind, LayoutParams, TimelineEvent, TimelineItem, TimelineMarker,
    build_events, build_markers, format_day, format_gap, layout, merge_items, year_starts,
};
use crate::model::{
    RegLink, RegPartner, RegTree, RtBundle, RtBundleState, SeriesOverviewState, SeriesPreviewRow,
    build_forest, partners_of,
};
use crate::ui::overview_common::{
    ACCENT, LIST_BOX, LIST_ROW_H, TextCursor, card_colors, paint_card_bg,
};
use crate::ui::rt_bundle_viewer::{bundle_date, bundle_open_action};

use super::registrations::{
    CHIP_H, Flow, all_deformable, distinct_regs, flow, gap_between, paint_chip, series_title,
    show_tree, tree_height,
};
use super::{
    CardSink, description_line, head_line, open_series, paint_thumb, select_series, show_list_row,
};

/// What the timeline asks its caller to change once drawing is done
/// (deferred-mutation convention).
#[derive(Default)]
pub(super) struct TimelineOutput {
    /// Expand/collapse clicks, by study UID.
    pub toggles: Vec<(String, bool)>,
    /// 🔗 chip clicks: unfold (`true`) or fold a study's registrations, by
    /// study UID.
    pub reg_toggles: Vec<(String, bool)>,
    /// "Show in the 🔗 layout" from a chip's context menu: switch to the
    /// registration view and outline these series there.
    pub show_in_registrations: Option<Vec<String>>,
}

/// Width of the axis column: tick labels, then the axis line.
const AXIS_W: f32 = 84.0;
/// Where the axis line runs, from the column's left edge.
const AXIS_X: f32 = 70.0;
/// An event's header line, and a marker's whole height.
const HEADER_H: f32 = 22.0;
/// The thumbnail strip under a collapsed event's header.
const STRIP_H: f32 = LIST_BOX + 8.0;
const STRIP_GAP: f32 = 4.0;
const MAX_STRIP: usize = 8;
/// Below this much free space between two entries, no interval label.
const GAP_LABEL_MIN: f32 = 14.0;
/// RT markers, distinct from the series accent.
const RT_COLOR: Color32 = Color32::from_rgb(0xD9, 0x6C, 0x2B);
/// The 🔗 chip at the right end of a registered study's header.
const REG_CHIP_W: f32 = 52.0;
/// The caption line over an unfolded registration section.
const REG_CAPTION_H: f32 = 18.0;
/// Space after each tree of an unfolded registration section.
const REG_TREE_GAP: f32 = 6.0;
/// How far the registration trees sit right of the study's own series list.
const REG_INDENT: f32 = 16.0;

/// The height of an unfolded registration section: caption, then each tree
/// and its gap (one gap alone when no tree is there to draw).
fn reg_section_height(trees: &[RegTree]) -> f32 {
    let body: f32 = trees.iter().map(|t| tree_height(t) + REG_TREE_GAP).sum();
    REG_CAPTION_H + body.max(REG_TREE_GAP)
}

/// How one event is drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// The header line only.
    Line,
    /// Header plus a thumbnail strip.
    Strip,
    /// Header plus a ☰ row per series.
    Rows,
}

/// The density decides how an untouched study starts out; the user's own
/// toggle is two-state, unfolded rows or the bare header line. Collapsing to
/// the thumbnail strip would keep most of the entry's height, so the click
/// would barely seem to do anything.
fn shape_of(density: Density, toggled: Option<bool>) -> Shape {
    match (toggled, density) {
        (Some(true), _) | (None, Density::Detailed) => Shape::Rows,
        (Some(false), _) | (None, Density::Compact) => Shape::Line,
        (None, Density::Normal) => Shape::Strip,
    }
}

fn shape_height(shape: Shape, n_rows: usize) -> f32 {
    match shape {
        Shape::Line => HEADER_H,
        Shape::Strip => HEADER_H + STRIP_H,
        Shape::Rows => HEADER_H + n_rows as f32 * (LIST_ROW_H + 2.0) + 2.0,
    }
}

fn event_days(events: &[TimelineEvent]) -> Vec<i32> {
    events.iter().filter_map(|e| e.when.map(|w| w.0)).collect()
}

pub(super) fn show_timeline_view(
    ui: &mut Ui,
    state: &SeriesOverviewState,
    shown: &[usize],
    rt: Option<&RtBundleState>,
    sink: &mut CardSink<'_>,
    out: &mut TimelineOutput,
) {
    let events = build_events(&state.rows, shown);
    // Every row by UID, for naming the far end of a registration link (which
    // may be filtered out of `shown`, or hidden by "Images only").
    let by_uid: HashMap<&str, &SeriesPreviewRow> = state
        .rows
        .iter()
        .map(|r| (r.series_instance_uid.as_str(), r))
        .collect();
    let (markers, undated_bundles) = rt.map_or((Vec::new(), 0), |rt| {
        build_markers(&rt.bundles, &state.view.needle())
    });
    // The rhythm a pause is measured against is the studies'; markers only
    // stand in when there are no dated studies at all.
    let mut days = event_days(&events);
    if days.is_empty() {
        days = markers.iter().map(|m| m.day).collect();
    }
    let density = state.timeline_density;
    let items = merge_items(&events, &markers, state.view.descending);

    let shape =
        |ev: &TimelineEvent| shape_of(density, state.timeline_expanded.get(&ev.study_uid).copied());

    // What each event's 🔗 chip has unfolded, by event index: the study's
    // own registrations only — its series and the series they are directly
    // registered with, laid out as the 🔗 layout lays out a group — not the
    // whole connected group, which in an RT history is often every series of
    // the patient. `None` while folded, or when no link touches the study (it
    // has no chip then).
    let links = &state.registrations.links;
    let order: Vec<&str> = if state.timeline_reg_expanded.is_empty() {
        Vec::new()
    } else {
        state
            .rows
            .iter()
            .map(|r| r.series_instance_uid.as_str())
            .collect()
    };
    let reg_sections: Vec<Option<Vec<RegTree>>> = events
        .iter()
        .map(|ev| {
            if !state.timeline_reg_expanded.contains(&ev.study_uid) {
                return None;
            }
            let own: HashSet<&str> = ev
                .rows
                .iter()
                .map(|&i| state.rows[i].series_instance_uid.as_str())
                .collect();
            let own_links: Vec<RegLink> = links
                .iter()
                .filter(|l| own.contains(l.moving.as_str()) || own.contains(l.fixed.as_str()))
                .cloned()
                .collect();
            (!own_links.is_empty()).then(|| build_forest(&own_links, &order))
        })
        .collect();
    // An entry shows its series (rows or strip) or its registrations, never
    // both: two lists of the same series one under the other read as one
    // list. While the registrations are unfolded, the series fold to the
    // header line; folding the registrations brings back what was there.
    let shape_at = |e: usize| {
        if reg_sections[e].is_some() {
            Shape::Line
        } else {
            shape(&events[e])
        }
    };
    let event_height = |e: usize| {
        shape_height(shape_at(e), events[e].rows.len())
            + reg_sections[e].as_deref().map_or(0.0, reg_section_height)
    };

    let sizes: Vec<(i32, f32)> = items
        .iter()
        .map(|it| {
            let h = match it.kind {
                ItemKind::Event(e) => event_height(e),
                ItemKind::Marker(_) => HEADER_H,
            };
            (it.day, h)
        })
        .collect();
    let lay = layout(&sizes, &LayoutParams::new(&days));

    let undated: Vec<usize> = (0..events.len())
        .filter(|&e| events[e].when.is_none())
        .collect();

    if items.is_empty() && undated.is_empty() {
        ui.add_space(4.0);
        ui.label(
            RichText::new("No dated studies match.")
                .italics()
                .color(Color32::GRAY),
        );
        return;
    }

    if !items.is_empty() {
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, lay.height + 4.0), Sense::hover());
        paint_axis(ui, rect, &items, &sizes, &lay);
        for (i, item) in items.iter().enumerate() {
            let r = Rect::from_min_size(
                Pos2::new(rect.left() + AXIS_W, rect.top() + lay.tops[i]),
                Vec2::new(width - AXIS_W, sizes[i].1),
            );
            if !ui.is_rect_visible(r) {
                continue;
            }
            match (item.kind, rt) {
                (ItemKind::Event(e), _) => {
                    let ev = &events[e];
                    let reg = reg_sections[e].as_deref();
                    show_event(ui, r, ev, shape_at(e), reg, state, &by_uid, sink, out);
                }
                (ItemKind::Marker(m), Some(rt)) => show_marker(ui, r, rt, &markers[m], sink),
                (ItemKind::Marker(_), None) => {}
            }
        }
        paint_sticky_year(ui, rect, &items, &lay);
    }

    if !undated.is_empty() || undated_bundles > 0 {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(AXIS_W);
            ui.label(RichText::new("Undated").strong());
        });
        ui.add_space(4.0);
        for e in undated {
            let ev = &events[e];
            let (r, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), event_height(e)),
                Sense::hover(),
            );
            let r = Rect::from_min_max(Pos2::new(r.left() + AXIS_W, r.top()), r.max);
            if ui.is_rect_visible(r) {
                let reg = reg_sections[e].as_deref();
                show_event(ui, r, ev, shape_at(e), reg, state, &by_uid, sink, out);
            }
            ui.add_space(4.0);
        }
        if undated_bundles > 0 {
            ui.horizontal(|ui| {
                ui.add_space(AXIS_W);
                ui.label(
                    RichText::new(format!(
                        "{undated_bundles} RT bundle(s) without a plan or structure set date \
                         are not on the axis — see the RT Bundles panel."
                    ))
                    .small()
                    .color(Color32::GRAY),
                );
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Axis
// ---------------------------------------------------------------------------

/// Where item `i` meets the axis: the middle of its header line.
fn anchor(rect: Rect, lay: &AxisLayout, i: usize) -> f32 {
    rect.top() + lay.tops[i] + HEADER_H / 2.0
}

fn paint_axis(ui: &Ui, rect: Rect, items: &[TimelineItem], sizes: &[(i32, f32)], lay: &AxisLayout) {
    let painter = ui.painter();
    let weak = ui.visuals().weak_text_color();
    let strong = ui.visuals().strong_text_color();
    let line = Stroke::new(1.5, ui.visuals().widgets.noninteractive.bg_stroke.color);
    let x = rect.left() + AXIS_X;
    let cards_x = rect.left() + AXIS_W + 6.0;

    // Only New Year is ticked (see `year_starts`); labels too close to the
    // one before are dropped.
    let mut tick_ys: Vec<(f32, i32)> = Vec::new();

    for i in 0..items.len().saturating_sub(1) {
        let (a, b) = (anchor(rect, lay, i), anchor(rect, lay, i + 1));
        let (da, db) = (items[i].day, items[i + 1].day);
        if let Some(br) = lay.break_after(i) {
            // A cut: the axis stops, zig-zags across the break, and resumes.
            let (t, bt) = (rect.top() + br.top + 4.0, rect.top() + br.bottom - 4.0);
            painter.line_segment([Pos2::new(x, a), Pos2::new(x, t)], line);
            painter.line_segment([Pos2::new(x, bt), Pos2::new(x, b)], line);
            let zig = [
                Pos2::new(x, t),
                Pos2::new(x - 4.0, t + (bt - t) * 0.25),
                Pos2::new(x + 4.0, t + (bt - t) * 0.5),
                Pos2::new(x - 4.0, t + (bt - t) * 0.75),
                Pos2::new(x, bt),
            ];
            painter.add(egui::Shape::line(zig.to_vec(), Stroke::new(1.0, weak)));
            painter.text(
                Pos2::new(cards_x, (t + bt) / 2.0),
                Align2::LEFT_CENTER,
                format!("… {} without data", format_gap(br.days)),
                FontId::proportional(11.0),
                weak,
            );
            continue;
        }
        painter.line_segment([Pos2::new(x, a), Pos2::new(x, b)], line);
        if da != db {
            // The interval and its year ticks go in the fixed step between the
            // two entries (see `model::timeline::layout`), never alongside one.
            let free_top = rect.top() + lay.tops[i] + sizes[i].1;
            let free = rect.top() + lay.tops[i + 1] - free_top;
            for (day, year) in year_starts(da, db) {
                let f = (day - da) as f32 / (db - da) as f32;
                tick_ys.push((free_top + free * f, year));
            }
            // The interval itself, in the same free space.
            if free >= GAP_LABEL_MIN {
                painter.text(
                    Pos2::new(cards_x, free_top + free / 2.0),
                    Align2::LEFT_CENTER,
                    format_gap(db - da),
                    FontId::proportional(10.5),
                    weak,
                );
            }
        }
    }

    let mut taken: Vec<f32> = Vec::new();
    for (y, year) in tick_ys {
        painter.line_segment(
            [Pos2::new(x - 8.0, y), Pos2::new(x, y)],
            Stroke::new(1.0, strong),
        );
        if taken.iter().all(|t| (t - y).abs() >= 13.0) {
            taken.push(y);
            painter.text(
                Pos2::new(x - 11.0, y),
                Align2::RIGHT_CENTER,
                year.to_string(),
                FontId::proportional(12.0),
                strong,
            );
        }
    }

    for (i, item) in items.iter().enumerate() {
        let c = Pos2::new(x, anchor(rect, lay, i));
        match item.kind {
            ItemKind::Event(_) => {
                painter.circle_filled(c, 4.5, ACCENT);
            }
            ItemKind::Marker(_) => paint_diamond(ui, c, 5.5, RT_COLOR),
        }
    }
}

fn paint_diamond(ui: &Ui, c: Pos2, r: f32, color: Color32) {
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            Pos2::new(c.x, c.y - r),
            Pos2::new(c.x + r, c.y),
            Pos2::new(c.x, c.y + r),
            Pos2::new(c.x - r, c.y),
        ],
        color,
        Stroke::NONE,
    ));
}

/// Once the axis has scrolled past its top, keep the year of what is at the
/// top of the viewport in sight — deep in a long history the year labels are
/// otherwise far away.
fn paint_sticky_year(ui: &Ui, rect: Rect, items: &[TimelineItem], lay: &AxisLayout) {
    let top = ui.clip_rect().top();
    if top <= rect.top() + 2.0 {
        return;
    }
    let Some(i) = (0..items.len())
        .rev()
        .find(|&i| anchor(rect, lay, i) <= top + HEADER_H)
    else {
        return;
    };
    let year = &format_day(items[i].day)[6..];
    let pos = Pos2::new(rect.left() + 4.0, top + 2.0);
    let font = FontId::proportional(12.0);
    let galley =
        ui.painter()
            .layout_no_wrap(year.to_owned(), font, ui.visuals().strong_text_color());
    let bg = Rect::from_min_size(pos, galley.size()).expand(3.0);
    ui.painter().rect_filled(bg, 3.0, ui.visuals().window_fill);
    ui.painter()
        .galley(pos, galley, ui.visuals().strong_text_color());
}

// ---------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn show_event(
    ui: &mut Ui,
    r: Rect,
    ev: &TimelineEvent,
    shape: Shape,
    reg: Option<&[RegTree]>,
    state: &SeriesOverviewState,
    by_uid: &HashMap<&str, &SeriesPreviewRow>,
    sink: &mut CardSink<'_>,
    out: &mut TimelineOutput,
) {
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(r)
            .layout(Layout::top_down(Align::Min))
            .id_salt(("series_timeline_event", &ev.study_uid)),
    );
    let ui = &mut child;
    // `shape_height` counts every pixel itself: egui's item spacing would add
    // 3 px per row and push a long study into the entry below it. The clip
    // keeps any remaining mismatch inside the entry's own slot.
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.set_clip_rect(r.intersect(ui.clip_rect()));
    let rows: Vec<&SeriesPreviewRow> = ev.rows.iter().map(|&i| &state.rows[i]).collect();
    let expanded = shape == Shape::Rows;

    // ── Header: click to expand or collapse ─────────────────────────────────
    let (hr, resp) = ui.allocate_exact_size(Vec2::new(r.width(), HEADER_H), Sense::click());

    // The registrations this study takes part in (plan-44 links), for the 🔗
    // chip at the header's right end. Registered on top of the header, like
    // a row's ⋮, so a click on it is not a toggle.
    let partners = if state.registrations.links.is_empty() {
        Vec::new()
    } else {
        let own: HashSet<&str> = rows
            .iter()
            .map(|r| r.series_instance_uid.as_str())
            .collect();
        partners_of(&state.registrations.links, &own)
    };
    let chip = (!partners.is_empty()).then(|| {
        let rect = Rect::from_center_size(
            Pos2::new(hr.right() - 4.0 - REG_CHIP_W / 2.0, hr.center().y),
            Vec2::new(REG_CHIP_W, CHIP_H),
        );
        let resp = ui.interact(
            rect,
            ui.scope_id().with(("series_timeline_reg", &ev.study_uid)),
            Sense::click(),
        );
        (rect, resp)
    });
    let chip_hovered = chip.as_ref().is_some_and(|(_, r)| r.hovered());
    let chip_clicked = chip.as_ref().is_some_and(|(_, r)| r.clicked());

    let c = card_colors(ui, resp.hovered() || chip_hovered);
    if resp.hovered() || chip_hovered {
        paint_card_bg(ui, hr, true, &c);
    }
    let date = ev
        .when
        .map_or_else(|| "undated".to_owned(), |(d, _)| format_day(d));
    let study = rows
        .first()
        .map(|r| r.study_description.trim())
        .filter(|d| !d.is_empty())
        .unwrap_or("Study without description");
    let n = rows.len();
    let text_w = hr.width()
        - 8.0
        - if chip.is_some() {
            REG_CHIP_W + 6.0
        } else {
            0.0
        };
    let mut cursor = TextCursor::new(hr.left() + 4.0, hr.top() + 3.0, text_w);
    cursor.line(
        ui,
        format!(
            "{} {date}  ·  {}  ·  {study}  ·  {n} series",
            if expanded { "▾" } else { "▸" },
            modalities(&rows),
        ),
        FontId::proportional(12.5),
        c.strong,
    );
    if resp.clicked() && !chip_clicked {
        if reg.is_some() {
            // Registrations showing: the header swaps them for the series
            // list (see `shape_at`, never both).
            out.reg_toggles.push((ev.study_uid.clone(), false));
            out.toggles.push((ev.study_uid.clone(), true));
        } else {
            out.toggles.push((ev.study_uid.clone(), !expanded));
        }
    }
    let _ = resp.on_hover_ui(|ui| {
        ui.label(RichText::new(study).strong());
        ui.label(format!("Date: {date}"));
        ui.label(format!("{n} series shown"));
        ui.label(RichText::new(&ev.study_uid).small().weak());
        if !partners.is_empty() {
            ui.separator();
            partner_lines(ui, &partners, by_uid);
        }
        ui.label(
            RichText::new(if expanded {
                "Click to collapse"
            } else {
                "Click to list every series"
            })
            .small()
            .weak(),
        );
    });

    if let Some((chip_rect, chip_resp)) = chip {
        let n_regs = partners
            .iter()
            .flat_map(|p| distinct_regs(&p.links))
            .map(|r| r.sop_uid.as_str())
            .collect::<HashSet<_>>()
            .len();
        let reg_open = reg.is_some();
        paint_chip(
            ui,
            chip_rect,
            &format!("{} 🔗 {n_regs}", if reg_open { "▾" } else { "▸" }),
            chip_resp.hovered(),
        );
        if chip_clicked {
            out.reg_toggles.push((ev.study_uid.clone(), !reg_open));
        }
        chip_resp.context_menu(|ui| {
            if ui.button("Show in the 🔗 Registrations layout").clicked() {
                // Every series of this study that a registration touches, once.
                let mut own: Vec<String> = Vec::new();
                for p in &partners {
                    if !own.contains(&p.own) {
                        own.push(p.own.clone());
                    }
                }
                out.show_in_registrations = Some(own);
                ui.close();
            }
        });
        let _ = chip_resp.on_hover_ui(|ui| {
            ui.label(
                RichText::new(format!(
                    "{n_regs} registration{} touch{} this study",
                    if n_regs == 1 { "" } else { "s" },
                    if n_regs == 1 { "es" } else { "" },
                ))
                .strong(),
            );
            partner_lines(ui, &partners, by_uid);
            ui.label(
                RichText::new(if reg_open {
                    "Click to fold them · right-click to show them in the 🔗 Registrations layout"
                } else {
                    "Click to unfold them here · right-click to show them in the 🔗 \
                     Registrations layout"
                })
                .small()
                .weak(),
            );
        });
    }

    // This study's series, outlined in its unfolded registration trees.
    let own_uids: Vec<String> = match reg {
        Some(_) => rows.iter().map(|r| r.series_instance_uid.clone()).collect(),
        None => Vec::new(),
    };

    match shape {
        Shape::Line => {}
        Shape::Rows => {
            for row in rows {
                show_list_row(ui, row, sink);
                ui.add_space(2.0);
            }
        }
        Shape::Strip => {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = STRIP_GAP;
                ui.add_space(4.0);
                let fit = ((ui.available_width() + STRIP_GAP) / (LIST_BOX + STRIP_GAP)).floor();
                let cap = (fit.max(1.0) as usize).min(MAX_STRIP);
                // Leave the last slot for "+k" when not everything fits.
                let thumbs = if rows.len() > cap {
                    cap - 1
                } else {
                    rows.len()
                };
                for row in &rows[..thumbs] {
                    mini_thumb(ui, row, sink);
                }
                if thumbs < rows.len() {
                    let more = rows.len() - thumbs;
                    let resp =
                        ui.add_sized(Vec2::splat(LIST_BOX), egui::Button::new(format!("+{more}")));
                    if resp.on_hover_text("List every series").clicked() {
                        out.toggles.push((ev.study_uid.clone(), true));
                    }
                }
            });
        }
    }

    // ── Unfolded registrations: the 🔗 layout's groups for this study ──────
    // Heights must match `reg_section_height`.
    if let Some(trees) = reg {
        let (cr, _) = ui.allocate_exact_size(Vec2::new(r.width(), REG_CAPTION_H), Sense::hover());
        let caption = if trees.is_empty() {
            "🔗 The registered series are not in this overview"
        } else {
            "🔗 This study's registrations · its series outlined"
        };
        ui.painter().text(
            Pos2::new(cr.left() + REG_INDENT, cr.center().y),
            Align2::LEFT_CENTER,
            caption,
            FontId::proportional(11.0),
            ui.visuals().weak_text_color(),
        );
        let mut no_scroll = false;
        for tree in trees {
            show_tree(
                ui,
                tree,
                by_uid,
                &own_uids,
                &mut no_scroll,
                REG_INDENT,
                sink,
            );
            ui.add_space(REG_TREE_GAP);
        }
        if trees.is_empty() {
            ui.add_space(REG_TREE_GAP);
        }
    }
}

/// One line per registered pair: `CT · #2 → MR · #5 · Head · 12.03.2026 ·
/// REG · same day`. The arrow runs from the moving series to the fixed one,
/// as in the 🔗 view; the distance in time is the only hint there is to what
/// the registration is for (a same-day fusion, or a follow-up aligned to a
/// baseline), so it is stated and not interpreted.
fn partner_lines(ui: &mut Ui, partners: &[RegPartner], by_uid: &HashMap<&str, &SeriesPreviewRow>) {
    for p in partners {
        let arrow = match flow(&p.links, &p.own) {
            Flow::Toward => "→",
            Flow::Away => "←",
            Flow::Both => "↔",
        };
        let kind = match distinct_regs(&p.links).len() {
            0 | 1 if all_deformable(&p.links) => "DEF".to_owned(),
            0 | 1 => "REG".to_owned(),
            n => format!("{n}×"),
        };
        let own = by_uid
            .get(p.own.as_str())
            .map_or_else(|| p.own.clone(), |r| head_line(r));
        let mut line = format!("{own} {arrow} {} · {kind}", series_title(by_uid, &p.other));
        if let Some(apart) = gap_between(by_uid, &p.own, &p.other) {
            line.push_str(" · ");
            line.push_str(&apart);
        }
        ui.label(line);
    }
}

/// The distinct modalities of an event, in display order: `CT, MR`.
fn modalities(rows: &[&SeriesPreviewRow]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for r in rows {
        let m = r.modality.trim();
        let m = if m.is_empty() { "?" } else { m };
        if !seen.contains(&m) {
            seen.push(m);
        }
    }
    seen.join(", ")
}

/// One thumbnail in a collapsed event's strip: click selects, double-click
/// opens — as a card does. The ⋮ menu is on the expanded rows.
fn mini_thumb(ui: &mut Ui, row: &SeriesPreviewRow, sink: &mut CardSink<'_>) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(LIST_BOX), Sense::click());
    if !ui.is_rect_visible(rect) {
        return;
    }
    sink.visible.insert(row.series_instance_uid.clone());
    let c = card_colors(ui, resp.hovered());
    paint_thumb(ui, rect, row, sink, &c, 14.0);
    if resp.hovered() {
        ui.painter()
            .rect_stroke(rect, 3.0, c.hover_stroke, egui::StrokeKind::Inside);
    }
    if resp.double_clicked() {
        open_series(sink, row);
    } else if resp.clicked() {
        select_series(sink, row);
    }
    let _ = resp.on_hover_ui(|ui| {
        ui.label(RichText::new(head_line(row)).strong());
        ui.label(description_line(row));
        ui.label(crate::dicomhelper::datetime::format_dicom_datetime(
            &row.series_date,
            &row.series_time,
        ));
        ui.label(
            RichText::new("Double-click to open · expand the study for more actions")
                .small()
                .weak(),
        );
    });
}

fn bundle_kind(b: &RtBundle) -> &'static str {
    if b.plan.is_some() {
        "RT plan"
    } else if b.structure_set.is_some() {
        "RT structure set"
    } else {
        "RT"
    }
}

fn show_marker(
    ui: &mut Ui,
    r: Rect,
    rt: &RtBundleState,
    m: &TimelineMarker,
    sink: &mut CardSink<'_>,
) {
    let Some(bundle) = rt.bundles.get(m.bundle_idx) else {
        return;
    };
    let resp = ui.interact(
        r,
        ui.scope_id().with(("series_timeline_marker", m.bundle_idx)),
        Sense::click(),
    );
    let c = card_colors(ui, resp.hovered());
    let selected = rt.highlight.is_some() && bundle.key() == rt.highlight.as_deref();
    if resp.hovered() || selected {
        paint_card_bg(ui, r, resp.hovered(), &c);
    }
    if selected {
        // The same outline the bundle's own card wears in the RT half.
        ui.painter().rect_stroke(
            r,
            4.0,
            Stroke::new(2.0, ui.visuals().selection.bg_fill),
            egui::StrokeKind::Inside,
        );
    }
    let mut cursor = TextCursor::new(r.left() + 4.0, r.top() + 3.0, r.width() - 8.0);
    cursor.line(
        ui,
        format!(
            "{}  ·  {}  ·  {}",
            bundle_kind(bundle),
            bundle.label,
            bundle_date(bundle)
        ),
        FontId::proportional(12.0),
        RT_COLOR,
    );

    let open = bundle_open_action(rt, m.bundle_idx, sink.pi);
    let can_open = open.is_some();
    if resp.double_clicked()
        && let Some(action) = open
    {
        sink.tree_actions.push(action);
    } else if resp.clicked()
        && let Some(key) = bundle.key()
    {
        sink.actions
            .push(super::SeriesOverviewAction::SelectRtBundle(key.to_owned()));
    }
    let _ = resp.on_hover_ui(|ui| {
        ui.label(RichText::new(&bundle.label).strong());
        if let Some(p) = &bundle.plan {
            let name = if p.plan_name.trim().is_empty() {
                &p.plan_label
            } else {
                &p.plan_name
            };
            ui.label(format!("Plan: {name}"));
        }
        if let Some(s) = &bundle.structure_set {
            ui.label(format!("Struct: {} · {} ROI(s)", s.ss_label, s.num_rois));
        }
        if !bundle.doses.is_empty() {
            ui.label(format!("Doses: {}", bundle.doses.len()));
        }
        ui.label(
            RichText::new(if can_open {
                "Click to show it in the RT Bundles panel · double-click to open"
            } else {
                "Click to show it in the RT Bundles panel · opens once the RT scan has finished"
            })
            .small()
            .weak(),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detailed_events_start_expanded_and_a_toggle_wins() {
        assert!(shape_of(Density::Detailed, None) == Shape::Rows);
        assert!(shape_of(Density::Detailed, Some(false)) == Shape::Line);
        assert!(shape_of(Density::Compact, None) == Shape::Line);
        assert!(shape_of(Density::Compact, Some(true)) == Shape::Rows);
        assert!(shape_of(Density::Normal, None) == Shape::Strip);
        // Collapsing really collapses, whatever the density started with.
        assert!(shape_of(Density::Normal, Some(false)) == Shape::Line);
    }
}
