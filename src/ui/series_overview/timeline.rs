//! The Series Overview's timeline view (plan-71): one entry per study on a
//! vertical time axis, newest on top, with the patient's RT bundles as markers.
//!
//! The layout is `model::timeline`; this module only paints it. The scale is
//! the data's own: few studies close together are drawn expanded on a day or
//! week axis, years of follow-ups as one line each on a quarter or year axis,
//! and a long pause is cut short by an axis break. An expanded study is the ☰
//! list's rows, so its series click, double-click and ⋮ exactly like a row.

use egui::{Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::model::timeline::{
    AxisLayout, Density, ItemKind, LayoutParams, TickUnit, TimelineEvent, TimelineItem,
    TimelineMarker, auto_density, build_events, build_markers, format_day, format_gap, layout,
    merge_items, resolve_density, tick_unit, ticks,
};
use crate::model::{RtBundle, RtBundleState, SeriesOverviewState, SeriesPreviewRow};
use crate::ui::overview_common::{
    ACCENT, LIST_BOX, LIST_ROW_H, TextCursor, card_colors, paint_card_bg,
};
use crate::ui::rt_bundle_viewer::{bundle_date, bundle_open_action};

use super::{
    CardSink, description_line, head_line, open_series, paint_thumb, select_series,
    show_list_row, visible_rows,
};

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

/// The height a typical event takes at `density` — what the axis is scaled to.
fn ref_height(density: Density) -> f32 {
    match density {
        Density::Detailed => shape_height(Shape::Rows, 2),
        Density::Normal => shape_height(Shape::Strip, 0),
        Density::Compact => shape_height(Shape::Line, 0),
    }
}

fn event_days(events: &[TimelineEvent]) -> Vec<i32> {
    events.iter().filter_map(|e| e.when.map(|w| w.0)).collect()
}

/// What Auto would choose for the rows on screen: `Normal · months`.
pub(super) fn scale_summary(state: &SeriesOverviewState) -> String {
    let events = build_events(&state.rows, &visible_rows(state));
    let days = event_days(&events);
    format!(
        "{} · {}",
        auto_density(&days).label(),
        tick_unit(&days).label()
    )
}

pub(super) fn show_timeline_view(
    ui: &mut Ui,
    state: &SeriesOverviewState,
    shown: &[usize],
    rt: Option<&RtBundleState>,
    sink: &mut CardSink<'_>,
    toggles: &mut Vec<(String, bool)>,
) {
    let events = build_events(&state.rows, shown);
    let (markers, undated_bundles) = rt.map_or((Vec::new(), 0), |rt| {
        build_markers(&rt.bundles, &state.view.needle())
    });
    // The scale is the studies'; markers only fall back to it when there are
    // no dated studies at all.
    let mut days = event_days(&events);
    if days.is_empty() {
        days = markers.iter().map(|m| m.day).collect();
    }
    let density = resolve_density(state.timeline_scale, &days);
    let unit = tick_unit(&days);
    let items = merge_items(&events, &markers, state.view.descending);

    let shape = |ev: &TimelineEvent| {
        shape_of(density, state.timeline_expanded.get(&ev.study_uid).copied())
    };
    let sizes: Vec<(i32, f32)> = items
        .iter()
        .map(|it| {
            let h = match it.kind {
                ItemKind::Event(e) => shape_height(shape(&events[e]), events[e].rows.len()),
                ItemKind::Marker(_) => HEADER_H,
            };
            (it.day, h)
        })
        .collect();
    let lay = layout(&sizes, &LayoutParams::new(&days, ref_height(density)));

    let undated: Vec<&TimelineEvent> = events.iter().filter(|e| e.when.is_none()).collect();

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
        paint_axis(ui, rect, &items, &sizes, &lay, unit);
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
                    show_event(ui, r, ev, shape(ev), state, sink, toggles);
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
        for ev in undated {
            let shape = shape(ev);
            let (r, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), shape_height(shape, ev.rows.len())),
                Sense::hover(),
            );
            let r = Rect::from_min_max(Pos2::new(r.left() + AXIS_W, r.top()), r.max);
            if ui.is_rect_visible(r) {
                show_event(ui, r, ev, shape, state, sink, toggles);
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

fn paint_axis(
    ui: &Ui,
    rect: Rect,
    items: &[TimelineItem],
    sizes: &[(i32, f32)],
    lay: &AxisLayout,
    unit: TickUnit,
) {
    let painter = ui.painter();
    let weak = ui.visuals().weak_text_color();
    let strong = ui.visuals().strong_text_color();
    let line = Stroke::new(1.5, ui.visuals().widgets.noninteractive.bg_stroke.color);
    let x = rect.left() + AXIS_X;
    let cards_x = rect.left() + AXIS_W + 6.0;

    // Ticks are collected first, so year labels can claim their place before
    // the ordinary ones are thinned around them.
    let mut tick_ys: Vec<(f32, String, bool)> = Vec::new();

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
            // Time runs only in the free space between the two entries (see
            // `model::timeline::layout`), never alongside an entry.
            let free_top = rect.top() + lay.tops[i] + sizes[i].1;
            let free = rect.top() + lay.tops[i + 1] - free_top;
            for t in ticks(da, db, unit) {
                if t.day == da || t.day == db {
                    continue;
                }
                let f = (t.day - da) as f32 / (db - da) as f32;
                tick_ys.push((free_top + free * f, t.label, t.year_start));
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
    let free = |taken: &[f32], y: f32| taken.iter().all(|t| (t - y).abs() >= 13.0);
    for pass_years in [true, false] {
        for (y, label, year) in &tick_ys {
            if *year != pass_years {
                continue;
            }
            let len = if *year { 8.0 } else { 4.0 };
            painter.line_segment(
                [Pos2::new(x - len, *y), Pos2::new(x, *y)],
                Stroke::new(1.0, if *year { strong } else { weak }),
            );
            if free(&taken, *y) {
                taken.push(*y);
                painter.text(
                    Pos2::new(x - len - 3.0, *y),
                    Align2::RIGHT_CENTER,
                    label,
                    if *year {
                        FontId::proportional(12.0)
                    } else {
                        FontId::proportional(10.5)
                    },
                    if *year { strong } else { weak },
                );
            }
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
    let galley = ui
        .painter()
        .layout_no_wrap(year.to_owned(), font, ui.visuals().strong_text_color());
    let bg = Rect::from_min_size(pos, galley.size()).expand(3.0);
    ui.painter()
        .rect_filled(bg, 3.0, ui.visuals().window_fill);
    ui.painter()
        .galley(pos, galley, ui.visuals().strong_text_color());
}

// ---------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------

fn show_event(
    ui: &mut Ui,
    r: Rect,
    ev: &TimelineEvent,
    shape: Shape,
    state: &SeriesOverviewState,
    sink: &mut CardSink<'_>,
    toggles: &mut Vec<(String, bool)>,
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
    let c = card_colors(ui, resp.hovered());
    if resp.hovered() {
        paint_card_bg(ui, hr, true, &c);
    }
    let date = ev.when.map_or_else(|| "undated".to_owned(), |(d, _)| format_day(d));
    let study = rows
        .first()
        .map(|r| r.study_description.trim())
        .filter(|d| !d.is_empty())
        .unwrap_or("Study without description");
    let n = rows.len();
    let mut cursor = TextCursor::new(hr.left() + 4.0, hr.top() + 3.0, hr.width() - 8.0);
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
    if resp.clicked() {
        toggles.push((ev.study_uid.clone(), !expanded));
    }
    let _ = resp.on_hover_ui(|ui| {
        ui.label(RichText::new(study).strong());
        ui.label(format!("Date: {date}"));
        ui.label(format!("{n} series shown"));
        ui.label(RichText::new(&ev.study_uid).small().weak());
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
                let thumbs = if rows.len() > cap { cap - 1 } else { rows.len() };
                for row in &rows[..thumbs] {
                    mini_thumb(ui, row, sink);
                }
                if thumbs < rows.len() {
                    let more = rows.len() - thumbs;
                    let resp = ui.add_sized(
                        Vec2::splat(LIST_BOX),
                        egui::Button::new(format!("+{more}")),
                    );
                    if resp.on_hover_text("List every series").clicked() {
                        toggles.push((ev.study_uid.clone(), true));
                    }
                }
            });
        }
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
        ui.id().with(("series_timeline_marker", m.bundle_idx)),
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
