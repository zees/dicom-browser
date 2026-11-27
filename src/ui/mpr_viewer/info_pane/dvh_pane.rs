use std::sync::Arc;

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::super::MprViewer;
use super::super::conformity::{Conformity, MetricIssue};
use super::super::dvh;
use super::super::types::PaneDirtyFlags;
use super::{TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY};

pub(super) fn render_dvh(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _geom: &crate::model::VolumeGeometry,
    _dirty: &mut PaneDirtyFlags,
) {
    // Refresh the cache lazily. The dose overlay is the first visible layer;
    // when there's no visible overlay we show a hint and bail.
    let dose_idx = viewer.overlays.iter().position(|o| o.visible);
    let Some(dose_idx) = dose_idx else {
        ui.label(
            RichText::new("Make a dose overlay visible to see the DVH.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    // Lazily compute DVH for visible structures that have a mesh ready. One
    // curve per frame, so a dozen ticked ROIs stream in instead of freezing.
    // The conformity metrics follow once the curves are done.
    if viewer.ensure_dvh_cache(dose_idx) || viewer.ensure_conformity_cache(dose_idx) {
        ui.ctx().request_repaint();
    }

    // Collect the (structure_idx, dvh) entries to draw, filtered by the DVH
    // selection set in the ROI table.
    let entries: Vec<(usize, &dvh::Dvh)> = (0..viewer.structures.len())
        .filter_map(|si| {
            if !viewer
                .structure_dvh_selected
                .get(si)
                .copied()
                .unwrap_or(false)
            {
                return None;
            }
            viewer
                .dvh
                .cache
                .get(si)
                .and_then(|c| c.as_ref())
                .map(|d| (si, d))
        })
        .collect();

    let any_selected = viewer.structure_dvh_selected.iter().any(|s| *s);
    if entries.is_empty() {
        let msg = if any_selected {
            "Computing DVH curves…"
        } else {
            "Tick the DVH column in the ROI panel to include structures here."
        };
        ui.label(RichText::new(msg).small().italics().color(TEXT_SECONDARY));
        if any_selected {
            ui.ctx().request_repaint();
        }
        return;
    }

    // X-axis maximum: the largest max-dose across visible curves, so all
    // structures share the same dose scale. Y-axis is volume fraction.
    let global_max_dose = entries
        .iter()
        .map(|(_, d)| d.max_dose_gy)
        .fold(0.0_f32, f32::max)
        .max(1e-6);

    // Layout: caption row, then the plot fills the rest of the pane.
    ui.label(
        RichText::new(format!(
            "Cumulative DVH — 100 % dose = {:.2} Gy",
            global_max_dose
        ))
        .color(TEXT_MUTED)
        .small(),
    );

    // Prescription targets among the DVH selection: a D_Rx marker on the plot
    // and a row in the metrics table below it.
    let targets: Vec<(usize, f32)> = viewer
        .prescription_targets()
        .into_iter()
        .filter(|(si, _)| entries.iter().any(|(e, _)| e == si))
        .map(|(si, t)| (si, t.prescription_dose_gy))
        .collect();
    let rx_markers: Vec<(f32, Color32)> = targets
        .iter()
        .map(|&(si, rx)| (rx, viewer.structures[si].color))
        .collect();

    let avail = ui.available_size();
    let table_height = if targets.is_empty() {
        0.0
    } else {
        // Header, one row per target, and the footnote line.
        CONFORMITY_ROW_H * (targets.len() + 2) as f32 + 10.0
    };
    let plot_height = (avail.y - 8.0 - table_height).max(160.0);
    let (rect, _resp) = ui.allocate_exact_size(Vec2::new(avail.x, plot_height), Sense::hover());
    let toggle_dose_axis = draw_dvh_plot(ui, rect, &entries, global_max_dose, &rx_markers, viewer);
    if !targets.is_empty() {
        ui.add_space(4.0);
        draw_conformity_table(ui, &targets, viewer);
    }

    // `entries` borrows the viewer, so the axis-unit switch is applied here,
    // once the last reader is done with it.
    drop(entries);
    if toggle_dose_axis {
        viewer.dvh.dose_axis_gy = !viewer.dvh.dose_axis_gy;
    }
}

/// X-axis gridline positions as (fraction of the axis, optional tick label).
///
/// In percent mode the axis is a fixed 0-100 % scale with a label every 20 %.
/// In Gy mode it still spans 0..`max_dose_gy` — the curves are unchanged — but
/// the gridlines land on round dose values so the labels read as doses.
fn x_axis_ticks(max_dose_gy: f32, gy: bool) -> Vec<(f32, Option<String>)> {
    if !gy {
        return (0..=10)
            .map(|t| {
                let label = (t % 2 == 0).then(|| format!("{}", t * 10));
                (t as f32 / 10.0, label)
            })
            .collect();
    }
    let step = nice_step(max_dose_gy / 6.0);
    let decimals = if step >= 1.0 {
        0
    } else if step >= 0.1 {
        1
    } else {
        2
    };
    let mut out = Vec::new();
    let mut dose = 0.0_f32;
    // The step is bounded below by the max dose, so this terminates; the cap
    // is belt and braces against a degenerate (denormal/NaN) dose grid.
    while dose <= max_dose_gy + 1e-4 && out.len() < 64 {
        out.push((dose / max_dose_gy, Some(format!("{dose:.decimals$}"))));
        dose += step;
    }
    out
}

/// Round `raw` up to the next 1/2/2.5/5/10 × 10^n, the usual "nice" axis step.
fn nice_step(raw: f32) -> f32 {
    if !raw.is_finite() || raw <= 0.0 {
        return 1.0;
    }
    let mag = 10f32.powf(raw.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0] {
        if raw <= m * mag {
            return m * mag;
        }
    }
    10.0 * mag
}

/// Draws the DVH plot. Returns `true` when the x-axis title was clicked, i.e.
/// the caller should flip the dose axis between % of max and absolute Gy (the
/// plot only holds the viewer immutably).
pub(super) fn draw_dvh_plot(
    ui: &Ui,
    rect: Rect,
    entries: &[(usize, &dvh::Dvh)],
    global_max_dose: f32,
    rx_markers: &[(f32, Color32)],
    viewer: &MprViewer,
) -> bool {
    let painter = ui.painter_at(rect);

    // Plot area: leave room for axis labels.
    let margin_left = 36.0;
    let margin_right = 8.0;
    let margin_top = 8.0;
    let margin_bottom = 26.0;
    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + margin_left, rect.top() + margin_top),
        Pos2::new(rect.right() - margin_right, rect.bottom() - margin_bottom),
    );

    painter.rect_filled(rect, 0.0, Color32::from_rgb(20, 20, 20));

    // Grid: horizontal lines (constant volume) every 10 %, vertical lines
    // (constant dose) wherever the x axis puts its ticks.
    let grid_stroke = Stroke::new(0.5, Color32::from_rgb(48, 48, 48));
    let axis_stroke = Stroke::new(1.0, Color32::from_rgb(140, 140, 140));
    let x_ticks = x_axis_ticks(global_max_dose, viewer.dvh.dose_axis_gy);
    for (frac, _) in &x_ticks {
        let x = plot.left() + frac * plot.width();
        painter.line_segment(
            [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
            grid_stroke,
        );
    }
    for t in 0..=10 {
        let y = plot.bottom() - (t as f32 / 10.0) * plot.height();
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            grid_stroke,
        );
    }

    // Axes.
    painter.line_segment(
        [
            Pos2::new(plot.left(), plot.top()),
            Pos2::new(plot.left(), plot.bottom()),
        ],
        axis_stroke,
    );
    painter.line_segment(
        [
            Pos2::new(plot.left(), plot.bottom()),
            Pos2::new(plot.right(), plot.bottom()),
        ],
        axis_stroke,
    );

    // Tick labels: dose along x, volume (0/20/40/60/80/100) along y.
    let tick_font = FontId::proportional(10.0);
    for (frac, label) in &x_ticks {
        let Some(label) = label else { continue };
        painter.text(
            Pos2::new(plot.left() + frac * plot.width(), plot.bottom() + 2.0),
            Align2::CENTER_TOP,
            label,
            tick_font.clone(),
            TEXT_MUTED,
        );
    }
    for t in (0..=10).step_by(2) {
        let y = plot.bottom() - (t as f32 / 10.0) * plot.height();
        painter.text(
            Pos2::new(plot.left() - 4.0, y),
            Align2::RIGHT_CENTER,
            format!("{}", t * 10),
            tick_font.clone(),
            TEXT_MUTED,
        );
    }

    // Axis titles. The x title is a click target that switches the dose axis
    // between relative (% of max) and absolute (Gy) units.
    let title_font = FontId::proportional(10.0);
    let x_title = if viewer.dvh.dose_axis_gy {
        "Dose (Gy)"
    } else {
        "Dose (% of max)"
    };
    let x_title_anchor = Pos2::new(plot.center().x, rect.bottom() - 2.0);
    let x_title_size = painter
        .layout_no_wrap(x_title.to_owned(), title_font.clone(), TEXT_SECONDARY)
        .size();
    let x_title_rect = Align2::CENTER_BOTTOM.anchor_size(x_title_anchor, x_title_size);
    let x_title_resp = ui.interact(
        x_title_rect.expand2(Vec2::new(6.0, 3.0)),
        ui.scope_id().with("dvh_x_axis_title"),
        Sense::click(),
    );
    let axis_clicked = x_title_resp.clicked();
    let x_title_color = if x_title_resp.hovered() {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };
    if x_title_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        painter.line_segment(
            [
                Pos2::new(x_title_rect.left(), x_title_rect.bottom()),
                Pos2::new(x_title_rect.right(), x_title_rect.bottom()),
            ],
            Stroke::new(1.0, x_title_color),
        );
    }
    painter.text(
        x_title_anchor,
        Align2::CENTER_BOTTOM,
        x_title,
        title_font,
        x_title_color,
    );
    x_title_resp.on_hover_text(if viewer.dvh.dose_axis_gy {
        "Click to show dose as % of the maximum"
    } else {
        "Click to show dose in Gy"
    });
    painter.text(
        Pos2::new(rect.left() + 2.0, plot.center().y),
        Align2::LEFT_CENTER,
        "Vol %",
        FontId::proportional(10.0),
        TEXT_SECONDARY,
    );

    // Prescription doses: a dashed vertical line per target, in its colour,
    // under the curves. The curve crosses it at the target's coverage.
    for &(rx, color) in rx_markers {
        let frac = rx / global_max_dose;
        if !(0.0..=1.0).contains(&frac) {
            continue;
        }
        let x = plot.left() + frac * plot.width();
        painter.add(egui::Shape::dashed_line(
            &[Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
            Stroke::new(1.0, color.gamma_multiply(0.8)),
            4.0,
            3.0,
        ));
    }

    // Curves. Draw the hovered structure's curve last (and thicker) so it
    // sits on top of its neighbours — mirrors the same highlight behaviour
    // the MPR viewports apply to contour outlines.
    let hovered = viewer.hovered_structure;
    // One polyline rather than a segment per point: the adaptive DVH emits up
    // to ~1025 points per curve, and per-segment shapes tessellate far worse.
    let draw_curve = |painter: &egui::Painter, si: usize, d: &dvh::Dvh, stroke: Stroke| {
        let pts: Vec<Pos2> = d
            .points
            .iter()
            .map(|(dose_gy, frac)| {
                let dose_pct = (*dose_gy / global_max_dose).clamp(0.0, 1.0);
                Pos2::new(
                    plot.left() + dose_pct * plot.width(),
                    plot.bottom() - frac.clamp(0.0, 1.0) * plot.height(),
                )
            })
            .collect();
        if pts.len() >= 2 {
            painter.add(egui::Shape::line(pts, stroke));
        }
        let _ = si;
    };
    for (si, d) in entries {
        if d.points.len() < 2 || d.max_dose_gy <= 0.0 {
            continue;
        }
        if hovered == Some(*si) {
            continue; // drawn after the loop, on top
        }
        let color = viewer.structures[*si].color;
        draw_curve(&painter, *si, d, Stroke::new(1.5, color));
    }
    if let Some(h) = hovered
        && let Some((si, d)) = entries.iter().find(|(si, _)| *si == h)
        && d.points.len() >= 2
        && d.max_dose_gy > 0.0
    {
        let color = viewer.structures[*si].color;
        draw_curve(&painter, *si, d, Stroke::new(3.0, color));
    }

    // Hover crosshair + per-curve readout tooltip.
    if let Some(hp) = ui.input(|i| i.pointer.hover_pos())
        && plot.contains(hp)
    {
        let dose_pct_at_cursor = ((hp.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
        let dose_gy_at_cursor = dose_pct_at_cursor * global_max_dose;

        // Vertical guide line at cursor x within the plot.
        painter.line_segment(
            [Pos2::new(hp.x, plot.top()), Pos2::new(hp.x, plot.bottom())],
            Stroke::new(0.5, Color32::from_rgba_unmultiplied(255, 255, 255, 120)),
        );

        // Per-curve sample at the cursor's dose. Paint a small dot and
        // collect readings for the tooltip.
        let mut readings: Vec<(usize, f32)> = Vec::with_capacity(entries.len());
        for (si, d) in entries {
            if d.points.len() < 2 || d.max_dose_gy <= 0.0 {
                continue;
            }
            let frac = sample_dvh_at_dose(d, dose_gy_at_cursor).clamp(0.0, 1.0);
            let y = plot.bottom() - frac * plot.height();
            painter.circle_filled(Pos2::new(hp.x, y), 3.0, viewer.structures[*si].color);
            readings.push((*si, frac));
        }

        if viewer.dvh.sort_alphabetical {
            readings.sort_by(|(si_a, _), (si_b, _)| {
                let a = viewer.structures.get(*si_a).map_or("", |s| s.name.as_str());
                let b = viewer.structures.get(*si_b).map_or("", |s| s.name.as_str());
                a.cmp(b)
            });
        } else {
            readings.sort_by(|(_, fa), (_, fb)| {
                fb.partial_cmp(fa).unwrap_or(std::cmp::Ordering::Equal)
            });
        }

        draw_dvh_hover_tooltip(
            &painter,
            hp,
            dose_gy_at_cursor,
            dose_pct_at_cursor * 100.0,
            &readings,
            viewer,
        );
    }

    axis_clicked
}

/// Row height of the conformity table, used to reserve its space below the plot.
const CONFORMITY_ROW_H: f32 = 18.0;

/// Shown when no External mesh restricted the isodose volumes. The External
/// ROI is usually auto-deferred as large, so it has no mesh until shown.
const BODY_NOTE: &str = "Isodose volumes include everything in the dose grid (couch, air): \
                         no External structure is loaded. Show it to restrict them to the body.";

/// `mm³` as `cm³`, with enough decimals for SRS-sized targets.
fn fmt_cm3(mm3: f32) -> String {
    let cm3 = mm3 / 1000.0;
    if cm3 < 1.0 {
        format!("{cm3:.3}")
    } else if cm3 < 10.0 {
        format!("{cm3:.2}")
    } else {
        format!("{cm3:.1}")
    }
}

/// Why a metric shows "—", in words.
fn issue_text(issue: &MetricIssue, m: &Conformity, viewer: &MprViewer) -> String {
    match issue {
        MetricIssue::TargetOutsideGrid => format!(
            "Only {:.0} % of the target lies inside the dose grid.",
            m.tv_in_grid * 100.0
        ),
        MetricIssue::NoCoverage => format!(
            "No part of the target reaches the prescription dose ({:.2} Gy).",
            m.rx_gy
        ),
        MetricIssue::ReachesGridEdge { level_gy } => format!(
            "The {level_gy:.2} Gy isodose reaches the edge of the dose grid, \
             so its volume beyond the grid is unknown."
        ),
        MetricIssue::MergedWith { level_gy, targets } => {
            let names: Vec<&str> = targets
                .iter()
                .filter_map(|&si| viewer.structures.get(si).map(|s| s.name.as_str()))
                .collect();
            format!(
                "The {level_gy:.2} Gy isodose merges with that of {}, \
                 so it cannot be attributed to this target alone.",
                names.join(", ")
            )
        }
    }
}

/// Footnotes shared by every metric hover of one target.
fn isodose_notes(m: &Conformity) -> String {
    let mut notes = Vec::new();
    for iso in [&m.piv, &m.piv50] {
        if iso.local_mm3 > 0.0 && iso.total_mm3 > iso.local_mm3 * 1.001 {
            notes.push(format!(
                "Counts only the {:.2} Gy isodose connected to this target \
                 ({} of {} cm³ in the grid).",
                iso.level_gy,
                fmt_cm3(iso.local_mm3),
                fmt_cm3(iso.total_mm3)
            ));
        }
    }
    notes.push(if m.body_restricted {
        "Isodose volumes are restricted to the External structure.".to_owned()
    } else {
        BODY_NOTE.to_owned()
    });
    notes.join("\n")
}

/// One metric cell: the value, or "—" with the reason on hover.
fn metric_cell(
    ui: &mut Ui,
    value: Result<f32, MetricIssue>,
    formula: String,
    m: &Conformity,
    viewer: &MprViewer,
) {
    let (text, hover) = match value {
        Ok(v) => (
            format!("{v:.2}"),
            format!("{formula}\n\n{}", isodose_notes(m)),
        ),
        Err(issue) => ("—".to_owned(), issue_text(&issue, m, viewer)),
    };
    ui.label(RichText::new(text).small().monospace().color(TEXT_PRIMARY))
        .on_hover_text(hover);
}

fn value_label(ui: &mut Ui, text: String) -> egui::Response {
    ui.label(RichText::new(text).small().monospace().color(TEXT_PRIMARY))
}

/// Conformity metrics of the DVH-selected prescription targets: one row per
/// `(structure index, D_Rx)`.
fn draw_conformity_table(ui: &mut Ui, targets: &[(usize, f32)], viewer: &MprViewer) {
    let header = |ui: &mut Ui, text: &str, hover: &str| {
        ui.label(RichText::new(text).small().color(TEXT_SECONDARY))
            .on_hover_text(hover);
    };
    egui::Grid::new(ui.scope_id().with("dvh_conformity_grid"))
        .striped(true)
        .min_row_height(CONFORMITY_ROW_H - 4.0)
        .spacing(Vec2::new(12.0, 4.0))
        .show(ui, |ui| {
            header(
                ui,
                "Target",
                "Prescription targets of the plan among the DVH selection",
            );
            header(
                ui,
                "D_Rx (Gy)",
                "Target Prescription Dose (300A,0026) of the plan's dose reference",
            );
            header(ui, "TV (cm³)", "Target volume inside the dose grid");
            header(
                ui,
                "Coverage",
                "TV_PIV / TV: share of the target receiving at least D_Rx",
            );
            header(
                ui,
                "CI RTOG",
                "PIV / TV (Shaw 1993). Ideal 1; blind to where the isodose lies.",
            );
            header(
                ui,
                "Paddick",
                "TV_PIV² / (TV × PIV) (Paddick 2000, ICRU 91). 0…1, ideal 1.",
            );
            header(
                ui,
                "GI",
                "PIV₅₀ / PIV (Paddick & Lippitz 2006). Lower means a steeper fall-off.",
            );
            ui.end_row();

            for &(si, rx) in targets {
                let s = &viewer.structures[si];
                ui.horizontal(|ui| {
                    let (swatch, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                    ui.painter().rect_filled(swatch, 1.0, s.color);
                    ui.label(RichText::new(&s.name).small().color(TEXT_PRIMARY));
                });
                value_label(ui, format!("{rx:.2}"));

                let m = match viewer.conformity(si) {
                    None => {
                        ui.label(
                            RichText::new("computing…")
                                .small()
                                .italics()
                                .color(TEXT_MUTED),
                        );
                        ui.end_row();
                        continue;
                    }
                    Some(None) => {
                        ui.label(
                            RichText::new("outside the dose grid")
                                .small()
                                .italics()
                                .color(TEXT_MUTED),
                        );
                        ui.end_row();
                        continue;
                    }
                    Some(Some(m)) => m,
                };

                let (tv, piv) = (fmt_cm3(m.tv_mm3), fmt_cm3(m.piv.local_mm3));
                let coverage = m.coverage().unwrap_or(0.0);
                value_label(ui, tv.clone());
                value_label(ui, format!("{:.1} %", coverage * 100.0)).on_hover_text(format!(
                    "TV_PIV / TV = {} / {tv} cm³",
                    fmt_cm3(m.tv_piv_mm3)
                ));
                metric_cell(
                    ui,
                    m.ci_rtog(),
                    format!("PIV / TV = {piv} / {tv} cm³"),
                    m,
                    viewer,
                );
                metric_cell(
                    ui,
                    m.ci_paddick(),
                    format!(
                        "TV_PIV² / (TV × PIV)\nTV_PIV {} · TV {tv} · PIV {piv} cm³\n\
                         = coverage {:.1} % × selectivity {:.1} %",
                        fmt_cm3(m.tv_piv_mm3),
                        coverage * 100.0,
                        m.selectivity().unwrap_or(0.0) * 100.0
                    ),
                    m,
                    viewer,
                );
                metric_cell(
                    ui,
                    m.gi(),
                    format!(
                        "PIV₅₀ / PIV = {} / {piv} cm³ (PIV₅₀ at {:.2} Gy)",
                        fmt_cm3(m.piv50.local_mm3),
                        m.piv50.level_gy
                    ),
                    m,
                    viewer,
                );
                ui.end_row();
            }
        });

    let unrestricted = targets
        .iter()
        .any(|&(si, _)| matches!(viewer.conformity(si), Some(Some(m)) if !m.body_restricted));
    if unrestricted {
        ui.label(
            RichText::new("Not restricted to the body (no External structure loaded).")
                .small()
                .italics()
                .color(TEXT_MUTED),
        )
        .on_hover_text(BODY_NOTE);
    }
}

/// Linearly interpolate the cumulative-volume fraction at `dose_gy` from the
/// stored DVH points (sorted by ascending dose). Outside the recorded range
/// the curve is clamped to the closest endpoint value, which matches the
/// physical interpretation: 1.0 at zero dose, ~0 beyond the max.
pub(super) fn sample_dvh_at_dose(d: &dvh::Dvh, dose_gy: f32) -> f32 {
    if d.points.is_empty() {
        return 0.0;
    }
    if dose_gy <= d.points[0].0 {
        return d.points[0].1;
    }
    let last = d.points.last().copied().unwrap();
    if dose_gy >= last.0 {
        return last.1;
    }
    // Binary search for the bracketing pair.
    let mut lo = 0usize;
    let mut hi = d.points.len() - 1;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if d.points[mid].0 <= dose_gy {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let (xa, ya) = d.points[lo];
    let (xb, yb) = d.points[hi];
    let denom = (xb - xa).max(1e-6);
    let t = ((dose_gy - xa) / denom).clamp(0.0, 1.0);
    ya + t * (yb - ya)
}

pub(super) fn draw_dvh_hover_tooltip(
    painter: &egui::Painter,
    anchor: Pos2,
    dose_gy: f32,
    dose_pct: f32,
    readings: &[(usize, f32)],
    viewer: &MprViewer,
) {
    const PAD: f32 = 6.0;
    const LINE_GAP: f32 = 2.0;
    const SWATCH: f32 = 9.0;
    const BG: Color32 = Color32::from_rgba_premultiplied(20, 20, 20, 230);
    const FG: Color32 = Color32::from_rgb(240, 240, 240);
    const STROKE_COL: Color32 = Color32::from_gray(90);

    let header_font = FontId::proportional(11.0);
    let body_font = FontId::monospace(10.0);

    let header = painter.layout_no_wrap(
        format!("Dose: {:.2} Gy  ({:.1}%)", dose_gy, dose_pct),
        header_font,
        FG,
    );

    // One galley per ROI line so we can paint each with its color swatch.
    let body: Vec<(Color32, Arc<egui::Galley>)> = readings
        .iter()
        .filter_map(|(si, frac)| {
            let s = viewer.structures.get(*si)?;
            let line = format!("{}: {:>5.1}%", s.name, frac * 100.0);
            Some((s.color, painter.layout_no_wrap(line, body_font.clone(), FG)))
        })
        .collect();

    let body_w = body.iter().map(|(_, g)| g.size().x).fold(0.0_f32, f32::max);
    let body_row_h = body
        .iter()
        .map(|(_, g)| g.size().y.max(SWATCH))
        .fold(0.0_f32, f32::max);
    let content_w = header.size().x.max(SWATCH + 6.0 + body_w);
    let content_h = header.size().y
        + if body.is_empty() {
            0.0
        } else {
            LINE_GAP + body.len() as f32 * body_row_h + (body.len() as f32 - 1.0) * LINE_GAP
        };
    let size = Vec2::new(content_w + PAD * 2.0, content_h + PAD * 2.0);

    let clip = painter.clip_rect();
    // Default placement: below and slightly right of the cursor.
    let mut tl = Pos2::new(anchor.x + 14.0, anchor.y + 14.0);
    if tl.x + size.x > clip.max.x {
        tl.x = anchor.x - 14.0 - size.x;
    }
    if tl.y + size.y > clip.max.y {
        tl.y = anchor.y - 14.0 - size.y;
    }
    tl.x = tl.x.max(clip.min.x + 2.0);
    tl.y = tl.y.max(clip.min.y + 2.0);

    let bg = Rect::from_min_size(tl, size);
    painter.rect_filled(bg, 3.0, BG);
    painter.rect_stroke(
        bg,
        3.0,
        Stroke::new(0.5, STROKE_COL),
        egui::StrokeKind::Outside,
    );

    let header_h = header.size().y;
    painter.galley(Pos2::new(tl.x + PAD, tl.y + PAD), header, FG);

    let mut y = tl.y + PAD + header_h + LINE_GAP;
    for (color, galley) in body {
        let swatch = Rect::from_min_size(
            Pos2::new(tl.x + PAD, y + (body_row_h - SWATCH) * 0.5),
            Vec2::splat(SWATCH),
        );
        painter.rect_filled(swatch, 1.0, color);
        painter.rect_stroke(
            swatch,
            1.0,
            Stroke::new(0.5, STROKE_COL),
            egui::StrokeKind::Outside,
        );
        painter.galley(
            Pos2::new(
                swatch.right() + 6.0,
                y + (body_row_h - galley.size().y) * 0.5,
            ),
            galley,
            FG,
        );
        y += body_row_h + LINE_GAP;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_axis_is_a_fixed_0_to_100_scale() {
        let ticks = x_axis_ticks(74.3, false);
        assert_eq!(ticks.len(), 11);
        assert_eq!(ticks.first().unwrap().1.as_deref(), Some("0"));
        assert_eq!(ticks.last().unwrap().1.as_deref(), Some("100"));
        assert_eq!(ticks.iter().filter(|(_, l)| l.is_some()).count(), 6);
    }

    #[test]
    fn gy_axis_ticks_are_round_doses_within_the_same_span() {
        let max = 74.3_f32;
        let ticks = x_axis_ticks(max, true);
        assert_eq!(ticks.first().unwrap().1.as_deref(), Some("0"));
        // Step of 20 Gy for a 74.3 Gy plan: 0, 20, 40, 60 (80 is off-scale).
        let labels: Vec<&str> = ticks.iter().filter_map(|(_, l)| l.as_deref()).collect();
        assert_eq!(labels, ["0", "20", "40", "60"]);
        for (frac, _) in &ticks {
            assert!((0.0..=1.0).contains(frac), "tick {frac} outside the axis");
        }
    }

    #[test]
    fn gy_axis_gains_decimals_for_low_dose_grids() {
        let ticks = x_axis_ticks(0.6, true);
        let labels: Vec<&str> = ticks.iter().filter_map(|(_, l)| l.as_deref()).collect();
        assert_eq!(labels, ["0.0", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6"]);
    }

    #[test]
    fn degenerate_max_dose_still_yields_a_bounded_tick_list() {
        for max in [1e-6_f32, f32::MIN_POSITIVE] {
            let ticks = x_axis_ticks(max, true);
            assert!(!ticks.is_empty() && ticks.len() <= 64);
        }
    }
}
