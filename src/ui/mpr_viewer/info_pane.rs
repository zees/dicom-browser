use std::sync::Arc;

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use super::{format_dicom_date, format_patient_name, MprViewer};
use super::types::{InfoPaneKind, MaximizedQuadrant, PaneDirtyFlags};
use super::structure_cache;
use super::dvh;
use super::three_d;
use super::bev as bev_mod;
use super::geometry::{scale3, add3, cross3, dot3, normalize3, voxel_to_patient, patient_to_voxel_unclamped};

const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 240, 240);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
const TEXT_MUTED: Color32 = Color32::from_rgb(170, 170, 170);
const TAB_ACTIVE_FILL: Color32 = Color32::from_rgb(54, 92, 138);
const TAB_IDLE_FILL: Color32 = Color32::from_rgb(36, 36, 36);
const TAB_STROKE: Color32 = Color32::from_rgb(96, 96, 96);

type RenderFn = fn(
    &mut MprViewer,
    &mut Ui,
    Option<(usize, usize, usize)>,
    (f32, f32, f32),
    &mut PaneDirtyFlags,
);

#[derive(Clone, Copy, PartialEq)]
enum PaneCategory {
    /// Renders in the 4th quadrant; mutually exclusive with other View panes.
    View,
    /// Renders in the sidebar Meta Information section; mutually exclusive
    /// with other Meta panes but independent of the active View pane.
    Meta,
}

struct InfoPanePlugin {
    kind: InfoPaneKind,
    label: &'static str,
    category: PaneCategory,
    is_visible: fn(&MprViewer) -> bool,
    render: RenderFn,
}

const INFO_PANES: &[InfoPanePlugin] = &[
    InfoPanePlugin {
        kind: InfoPaneKind::ThreeD,
        label: "3D",
        category: PaneCategory::View,
        is_visible: |viewer| viewer.volume.is_some(),
        render: render_three_d,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::MlcView,
        label: "MLC",
        category: PaneCategory::View,
        is_visible: |viewer| viewer.rt_plan.is_some(),
        render: render_mlc_view,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Dvh,
        label: "DVH",
        category: PaneCategory::View,
        is_visible: |viewer| !viewer.structures.is_empty() && !viewer.overlays.is_empty(),
        render: render_dvh,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::RoiTable,
        label: "ROIs",
        category: PaneCategory::Meta,
        is_visible: |viewer| !viewer.structures.is_empty(),
        render: render_roi_table,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::DoseWash,
        label: "Dose",
        category: PaneCategory::Meta,
        is_visible: |viewer| !viewer.overlays.is_empty(),
        render: render_dose_wash,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Markers,
        label: "Geometry",
        category: PaneCategory::Meta,
        is_visible: |_viewer| true,
        render: render_geometry,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Registration,
        label: "Overlay",
        category: PaneCategory::View,
        is_visible: |viewer| viewer.reg_secondary.is_some(),
        render: render_registration_overlay,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Bev,
        label: "BEV",
        category: PaneCategory::View,
        is_visible: |viewer| viewer.rt_plan.is_some(),
        render: render_bev_dummy,
    },
];

fn render_dvh(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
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

    // Lazily compute DVH for visible structures that have a mesh ready.
    viewer.ensure_dvh_cache(dose_idx);

    // Collect the (structure_idx, dvh) entries to draw, filtered by the DVH
    // selection set in the ROI table.
    let entries: Vec<(usize, &dvh::Dvh)> = (0..viewer.structures.len())
        .filter_map(|si| {
            if !viewer.structure_dvh_selected.get(si).copied().unwrap_or(false) {
                return None;
            }
            viewer.dvh_cache.get(si).and_then(|c| c.as_ref()).map(|d| (si, d))
        })
        .collect();

    let any_selected = viewer.structure_dvh_selected.iter().any(|s| *s);
    if entries.is_empty() {
        let msg = if any_selected {
            "Computing DVH curves…"
        } else {
            "Tick the DVH column in the ROI panel to include structures here."
        };
        ui.label(
            RichText::new(msg)
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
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

    // Layout: caption row, plot area, legend below.
    ui.label(
        RichText::new(format!(
            "Cumulative DVH — 100 % dose = {:.2} Gy",
            global_max_dose
        ))
        .color(TEXT_MUTED)
        .small(),
    );

    let avail = ui.available_size();
    let plot_height = (avail.y - 90.0).max(160.0);
    let (rect, _resp) = ui.allocate_exact_size(
        Vec2::new(avail.x, plot_height),
        Sense::hover(),
    );
    draw_dvh_plot(ui, rect, &entries, global_max_dose, viewer);

    ui.add_space(6.0);
    draw_dvh_legend(ui, &entries, viewer);
}

fn draw_dvh_plot(
    ui: &Ui,
    rect: Rect,
    entries: &[(usize, &dvh::Dvh)],
    global_max_dose: f32,
    viewer: &MprViewer,
) {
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

    // Grid + ticks every 10 %.
    let grid_stroke = Stroke::new(0.5, Color32::from_rgb(48, 48, 48));
    let axis_stroke = Stroke::new(1.0, Color32::from_rgb(140, 140, 140));
    for t in 0..=10 {
        let frac = t as f32 / 10.0;
        // Vertical gridline (constant dose)
        let x = plot.left() + frac * plot.width();
        painter.line_segment(
            [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
            grid_stroke,
        );
        // Horizontal gridline (constant volume)
        let y = plot.bottom() - frac * plot.height();
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            grid_stroke,
        );
    }

    // Axes.
    painter.line_segment(
        [Pos2::new(plot.left(), plot.top()), Pos2::new(plot.left(), plot.bottom())],
        axis_stroke,
    );
    painter.line_segment(
        [Pos2::new(plot.left(), plot.bottom()), Pos2::new(plot.right(), plot.bottom())],
        axis_stroke,
    );

    // Tick labels (0/20/40/60/80/100).
    let tick_font = FontId::proportional(10.0);
    for t in (0..=10).step_by(2) {
        let frac = t as f32 / 10.0;
        let x = plot.left() + frac * plot.width();
        painter.text(
            Pos2::new(x, plot.bottom() + 2.0),
            Align2::CENTER_TOP,
            format!("{}", t * 10),
            tick_font.clone(),
            TEXT_MUTED,
        );
        let y = plot.bottom() - frac * plot.height();
        painter.text(
            Pos2::new(plot.left() - 4.0, y),
            Align2::RIGHT_CENTER,
            format!("{}", t * 10),
            tick_font.clone(),
            TEXT_MUTED,
        );
    }

    // Axis titles.
    painter.text(
        Pos2::new(plot.center().x, rect.bottom() - 2.0),
        Align2::CENTER_BOTTOM,
        "Dose (% of max)",
        FontId::proportional(10.0),
        TEXT_SECONDARY,
    );
    painter.text(
        Pos2::new(rect.left() + 2.0, plot.center().y),
        Align2::LEFT_CENTER,
        "Vol %",
        FontId::proportional(10.0),
        TEXT_SECONDARY,
    );

    // Curves. Draw the hovered structure's curve last (and thicker) so it
    // sits on top of its neighbours — mirrors the same highlight behaviour
    // the MPR viewports apply to contour outlines.
    let hovered = viewer.hovered_structure;
    let draw_curve = |painter: &egui::Painter, si: usize, d: &dvh::Dvh, stroke: Stroke| {
        let mut prev: Option<Pos2> = None;
        for (dose_gy, frac) in &d.points {
            let dose_pct = (*dose_gy / global_max_dose).clamp(0.0, 1.0);
            let x = plot.left() + dose_pct * plot.width();
            let y = plot.bottom() - frac.clamp(0.0, 1.0) * plot.height();
            let p = Pos2::new(x, y);
            if let Some(pp) = prev {
                painter.line_segment([pp, p], stroke);
            }
            prev = Some(p);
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
    if let Some(h) = hovered {
        if let Some((si, d)) = entries.iter().find(|(si, _)| *si == h) {
            if d.points.len() >= 2 && d.max_dose_gy > 0.0 {
                let color = viewer.structures[*si].color;
                draw_curve(&painter, *si, d, Stroke::new(3.0, color));
            }
        }
    }

    // Hover crosshair + per-curve readout tooltip.
    if let Some(hp) = ui.input(|i| i.pointer.hover_pos()) {
        if plot.contains(hp) {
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
                painter.circle_filled(
                    Pos2::new(hp.x, y),
                    3.0,
                    viewer.structures[*si].color,
                );
                readings.push((*si, frac));
            }

            if viewer.dvh_sort_alphabetical {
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
    }
}

/// Linearly interpolate the cumulative-volume fraction at `dose_gy` from the
/// stored DVH points (sorted by ascending dose). Outside the recorded range
/// the curve is clamped to the closest endpoint value, which matches the
/// physical interpretation: 1.0 at zero dose, ~0 beyond the max.
fn sample_dvh_at_dose(d: &dvh::Dvh, dose_gy: f32) -> f32 {
    if d.points.is_empty() { return 0.0; }
    if dose_gy <= d.points[0].0 { return d.points[0].1; }
    let last = d.points.last().copied().unwrap();
    if dose_gy >= last.0 { return last.1; }
    // Binary search for the bracketing pair.
    let mut lo = 0usize;
    let mut hi = d.points.len() - 1;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if d.points[mid].0 <= dose_gy { lo = mid; } else { hi = mid; }
    }
    let (xa, ya) = d.points[lo];
    let (xb, yb) = d.points[hi];
    let denom = (xb - xa).max(1e-6);
    let t = ((dose_gy - xa) / denom).clamp(0.0, 1.0);
    ya + t * (yb - ya)
}

fn draw_dvh_hover_tooltip(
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
    let body_font   = FontId::monospace(10.0);

    let header = painter.layout_no_wrap(
        format!("Dose: {:.2} Gy  ({:.1}%)", dose_gy, dose_pct),
        header_font,
        FG,
    );

    // One galley per ROI line so we can paint each with its color swatch.
    let body: Vec<(Color32, std::sync::Arc<egui::Galley>)> = readings
        .iter()
        .filter_map(|(si, frac)| {
            let s = viewer.structures.get(*si)?;
            let line = format!("{}: {:>5.1}%", s.name, frac * 100.0);
            Some((s.color, painter.layout_no_wrap(line, body_font.clone(), FG)))
        })
        .collect();

    let body_w = body.iter()
        .map(|(_, g)| g.size().x)
        .fold(0.0_f32, f32::max);
    let body_row_h = body.iter()
        .map(|(_, g)| g.size().y.max(SWATCH))
        .fold(0.0_f32, f32::max);
    let content_w = header.size().x.max(SWATCH + 6.0 + body_w);
    let content_h = header.size().y
        + if body.is_empty() { 0.0 } else {
            LINE_GAP + body.len() as f32 * body_row_h + (body.len() as f32 - 1.0) * LINE_GAP
        };
    let size = Vec2::new(content_w + PAD * 2.0, content_h + PAD * 2.0);

    let clip = painter.clip_rect();
    // Default placement: below and slightly right of the cursor.
    let mut tl = Pos2::new(anchor.x + 14.0, anchor.y + 14.0);
    if tl.x + size.x > clip.max.x { tl.x = anchor.x - 14.0 - size.x; }
    if tl.y + size.y > clip.max.y { tl.y = anchor.y - 14.0 - size.y; }
    tl.x = tl.x.max(clip.min.x + 2.0);
    tl.y = tl.y.max(clip.min.y + 2.0);

    let bg = Rect::from_min_size(tl, size);
    painter.rect_filled(bg, 3.0, BG);
    painter.rect_stroke(bg, 3.0, Stroke::new(0.5, STROKE_COL), egui::StrokeKind::Outside);

    let header_h = header.size().y;
    painter.galley(Pos2::new(tl.x + PAD, tl.y + PAD), header, FG);

    let mut y = tl.y + PAD + header_h + LINE_GAP;
    for (color, galley) in body {
        let swatch = Rect::from_min_size(
            Pos2::new(tl.x + PAD, y + (body_row_h - SWATCH) * 0.5),
            Vec2::splat(SWATCH),
        );
        painter.rect_filled(swatch, 1.0, color);
        painter.rect_stroke(swatch, 1.0, Stroke::new(0.5, STROKE_COL), egui::StrokeKind::Outside);
        painter.galley(
            Pos2::new(swatch.right() + 6.0, y + (body_row_h - galley.size().y) * 0.5),
            galley,
            FG,
        );
        y += body_row_h + LINE_GAP;
    }
}

fn draw_dvh_legend(ui: &mut Ui, entries: &[(usize, &dvh::Dvh)], viewer: &MprViewer) {
    ui.horizontal_wrapped(|ui| {
        for (si, d) in entries {
            let s = &viewer.structures[*si];
            let (sw_rect, _) = ui.allocate_exact_size(Vec2::new(12.0, 10.0), Sense::hover());
            ui.painter().rect_filled(sw_rect, 1.0, s.color);
            ui.painter().rect_stroke(
                sw_rect,
                1.0,
                Stroke::new(0.5, TAB_STROKE),
                egui::StrokeKind::Outside,
            );
            ui.label(
                RichText::new(format!(
                    "{}  ({:.1} cm³, max {:.2} Gy)",
                    s.name,
                    d.total_volume_mm3 / 1000.0,
                    d.max_dose_gy,
                ))
                .small()
                .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);
        }
    });
}
pub(super) fn ensure_active_info_pane(viewer: &mut MprViewer) {
    // ── View pane: must stay a visible View pane ─────────────────────────────
    let view_plugin = plugin_for(viewer.active_info_pane);
    let view_valid = view_plugin.category == PaneCategory::View
        && (view_plugin.is_visible)(viewer);
    if !view_valid {
        if let Some(p) = INFO_PANES
            .iter()
            .filter(|p| p.category == PaneCategory::View)
            .find(|p| (p.is_visible)(viewer))
        {
            viewer.active_info_pane = p.kind;
        }
        if viewer.maximized_quadrant == Some(MaximizedQuadrant::InfoPane)
            && !pane_supports_maximize(viewer.active_info_pane)
        {
            viewer.maximized_quadrant = None;
        }
    }

    // ── Meta pane: deactivate if it is no longer visible ─────────────────────
    if let Some(meta_kind) = viewer.active_meta_pane {
        if !(plugin_for(meta_kind).is_visible)(viewer) {
            viewer.active_meta_pane = None;
        }
    }
}

pub(super) fn show_info_sidebar(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    ensure_active_info_pane(viewer);

    ui.vertical(|ui| {
        ui.style_mut().visuals.override_text_color = Some(TEXT_PRIMARY);

        ui.label(RichText::new("Patient").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_patient_summary(viewer, ui);

        if !viewer.loaded_instances.is_empty() {
            ui.separator();
            ui.label(RichText::new("Loaded Instances").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            show_loaded_instances(viewer, ui);
        }

        ui.separator();
        ui.label(RichText::new("Center").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_cursor_coordinates(viewer, ui, vol_dims, spacing, dirty);

        ui.separator();
        ui.label(RichText::new("View Panes").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_view_pane_buttons(viewer, ui);

        ui.separator();
        ui.label(RichText::new("Meta Information").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_meta_info_section(viewer, ui, vol_dims, spacing, dirty);

        ui.style_mut().visuals.override_text_color = None;
    });
}

fn show_view_pane_buttons(viewer: &mut MprViewer, ui: &mut Ui) {
    let visible_view_plugins: Vec<&'static InfoPanePlugin> = INFO_PANES
        .iter()
        .filter(|p| p.category == PaneCategory::View && (p.is_visible)(viewer))
        .collect();

    let btn_w = ((ui.available_width() - 4.0) / 2.0).max(1.0);

    egui::Grid::new("view_pane_buttons")
        .num_columns(2)
        .spacing([4.0, 4.0])
        .show(ui, |ui| {
            for (i, plugin) in visible_view_plugins.iter().enumerate() {
                let selected = viewer.active_info_pane == plugin.kind;
                let label = RichText::new(pane_button_label(plugin, viewer))
                    .size(12.0)
                    .color(TEXT_PRIMARY);
                let button = egui::Button::new(label)
                    .fill(if selected { TAB_ACTIVE_FILL } else { TAB_IDLE_FILL })
                    .stroke(egui::Stroke::new(1.0, TAB_STROKE));
                if ui.add_sized([btn_w, 22.0], button).clicked() {
                    viewer.active_info_pane = plugin.kind;
                    if viewer.maximized_quadrant == Some(MaximizedQuadrant::InfoPane)
                        && !pane_supports_maximize(plugin.kind)
                    {
                        viewer.maximized_quadrant = None;
                    }
                }
                if (i + 1) % 2 == 0 {
                    ui.end_row();
                }
            }
            if visible_view_plugins.len() % 2 != 0 {
                ui.label("");
                ui.end_row();
            }
        });
}

fn show_meta_info_section(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    // Context-sensitive controls for the active View pane.
    if viewer.active_info_pane == InfoPaneKind::ThreeD {
        show_threed_meta_controls(viewer, ui);
        ui.add_space(6.0);
    }
    if viewer.active_info_pane == InfoPaneKind::MlcView {
        show_mlc_beam_selector(viewer, ui);
        ui.add_space(6.0);
    }
    if viewer.active_info_pane == InfoPaneKind::Bev {
        show_bev_meta_controls(viewer, ui);
        ui.add_space(6.0);
    }

    // Toggle buttons for visible Meta panes — mutually exclusive.
    let visible_meta: Vec<&'static InfoPanePlugin> = INFO_PANES
        .iter()
        .filter(|p| p.category == PaneCategory::Meta && (p.is_visible)(viewer))
        .collect();

    if visible_meta.is_empty() {
        if viewer.active_info_pane != InfoPaneKind::ThreeD {
            ui.label(
                RichText::new("No meta data available.")
                    .small()
                    .italics()
                    .color(TEXT_MUTED),
            );
        }
        return;
    }

    ui.horizontal_wrapped(|ui| {
        for plugin in &visible_meta {
            let active = viewer.active_meta_pane == Some(plugin.kind);
            let label = RichText::new(pane_button_label(plugin, viewer))
                .size(12.0)
                .color(TEXT_PRIMARY);
            let btn = egui::Button::new(label)
                .fill(if active { TAB_ACTIVE_FILL } else { TAB_IDLE_FILL })
                .stroke(egui::Stroke::new(1.0, TAB_STROKE));
            if ui.add(btn).clicked() {
                viewer.active_meta_pane = if active { None } else { Some(plugin.kind) };
            }
        }
    });

    // Content for the active meta pane.
    let Some(meta_kind) = viewer.active_meta_pane else {
        return;
    };
    let Some(meta_plugin) = visible_meta.iter().find(|p| p.kind == meta_kind) else {
        return;
    };

    ui.add_space(4.0);
    ui.separator();

    egui::ScrollArea::vertical()
        .id_salt(("meta_pane_content", meta_plugin.label))
        .max_height(240.0)
        .show(ui, |ui| {
            match meta_kind {
                InfoPaneKind::RoiTable => render_roi_table_compact(viewer, ui, dirty),
                InfoPaneKind::Markers  => render_geometry_compact(viewer, ui, vol_dims, spacing, dirty),
                _                      => (meta_plugin.render)(viewer, ui, vol_dims, spacing, dirty),
            }
        });
}

fn show_threed_meta_controls(viewer: &mut MprViewer, ui: &mut Ui) {
    if viewer.rt_plan.is_some() {
        ui.checkbox(&mut viewer.show_treatment_beams, "Display treatment beams");
        ui.checkbox(&mut viewer.show_setup_beams,     "Display setup beams");
    }
    ui.checkbox(&mut viewer.show_bone_surface,    "Show bone iso-surface");
}

fn show_bev_meta_controls(viewer: &mut MprViewer, ui: &mut Ui) {
    let Some(rt_plan) = viewer.rt_plan.as_ref() else {
        ui.label(
            RichText::new("No RT Plan attached.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    ui.horizontal(|ui| {
        ui.label(RichText::new("Plan").small().color(TEXT_SECONDARY));
        ui.label(RichText::new(&rt_plan.label).small().color(TEXT_PRIMARY));
    });
    ui.add_space(2.0);

    let beam_choices: Vec<(usize, String)> = rt_plan
        .beams
        .iter()
        .enumerate()
        .map(|(idx, beam)| {
            let label = if beam.name.is_empty() {
                format!("Beam {}", beam.number)
            } else {
                format!("{} ({})", beam.name, beam.number)
            };
            (idx, label)
        })
        .collect();

    if beam_choices.is_empty() {
        ui.label(
            RichText::new("No beams in plan.")
                .small()
                .color(TEXT_MUTED),
        );
        return;
    }

    let selected = viewer
        .bev_state
        .active_beam
        .min(beam_choices.len().saturating_sub(1));
    let sel_label = beam_choices
        .get(selected)
        .map(|(_, l)| l.clone())
        .unwrap_or_default();
    egui::ComboBox::from_id_salt("bev_beam_sel")
        .selected_text(sel_label)
        .width(ui.available_width())
        .show_ui(ui, |ui| {
            for (idx, label) in &beam_choices {
                if ui
                    .selectable_label(viewer.bev_state.active_beam == *idx, label)
                    .clicked()
                {
                    viewer.set_active_beam(*idx);
                }
            }
        });

    let Some(beam) = viewer.active_beam() else { return; };
    let cp_idx = viewer
        .bev_state
        .active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = &beam.control_points[cp_idx];

    ui.add_space(4.0);
    egui::Grid::new("bev_meta_grid")
        .num_columns(2)
        .spacing([6.0, 2.0])
        .show(ui, |ui| {
            ui.label(RichText::new("CP").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{}/{}", cp_idx + 1, beam.control_points.len()))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
            ui.label(RichText::new("Gantry").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{:.1}°", cp.gantry_angle_deg))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
            ui.label(RichText::new("Collimator").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{:.1}°", cp.collimator_angle_deg))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
            ui.label(RichText::new("Table").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{:.1}°", cp.patient_support_angle_deg))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
            ui.label(RichText::new("Zoom").small().color(TEXT_SECONDARY));
            ui.label(
                RichText::new(format!("{:.2}x", viewer.bev_state.zoom))
                    .small()
                    .color(TEXT_PRIMARY),
            );
            ui.end_row();
        });
}

fn show_mlc_beam_selector(viewer: &mut MprViewer, ui: &mut Ui) {
    let Some(rt_plan) = viewer.rt_plan.as_ref() else { return; };
    let beam_choices: Vec<(usize, String)> = rt_plan
        .beams
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let label = if b.name.is_empty() {
                format!("Beam {}", b.number)
            } else {
                format!("{} ({})", b.name, b.number)
            };
            (i, label)
        })
        .collect();
    if beam_choices.is_empty() {
        return;
    }
    let selected = viewer
        .bev_state
        .active_beam
        .min(beam_choices.len().saturating_sub(1));
    let sel_label = beam_choices
        .get(selected)
        .map(|(_, l)| l.clone())
        .unwrap_or_default();
    egui::ComboBox::from_id_salt("mlc_beam_sel")
        .selected_text(sel_label)
        .width(ui.available_width())
        .show_ui(ui, |ui| {
            for (idx, label) in &beam_choices {
                if ui
                    .selectable_label(viewer.bev_state.active_beam == *idx, label)
                    .clicked()
                {
                    viewer.set_active_beam(*idx);
                }
            }
        });
}

pub(super) fn show_info_content(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    ensure_active_info_pane(viewer);

    let plugin = plugin_for(viewer.active_info_pane);
    // Capture the full pane rect before render funcs allocate from it — the
    // maximize/restore button anchors to this rect's top-right.
    let outer_rect = ui.available_rect_before_wrap();

    // Views that manage their own input (scroll/drag) fill the entire content
    // area — skip the header and scroll wrapper so nothing intercepts their events.
    if viewer.active_info_pane == InfoPaneKind::MlcView
        || viewer.active_info_pane == InfoPaneKind::ThreeD
        || viewer.active_info_pane == InfoPaneKind::Bev
    {
        (plugin.render)(viewer, ui, vol_dims, spacing, dirty);
    } else {
        ui.vertical(|ui| {
            ui.style_mut().visuals.override_text_color = Some(TEXT_PRIMARY);
            ui.horizontal(|ui| {
                ui.label(RichText::new(plugin.label).strong().color(TEXT_PRIMARY));
            });
            ui.separator();

            egui::ScrollArea::vertical()
                .id_salt(("mpr_info_content", plugin.label))
                .show(ui, |ui| {
                    (plugin.render)(viewer, ui, vol_dims, spacing, dirty);
                });
            ui.style_mut().visuals.override_text_color = None;
        });
    }

    // Draw the maximize/restore button last so it overlays the pane content
    // (the 3D pane paints a wgpu callback; the button is regular egui shapes
    // and paints in insertion order, i.e. on top).
    if viewer.active_info_pane == InfoPaneKind::Dvh {
        draw_dvh_sort_button(viewer, ui, outer_rect);
    }
    draw_maximize_button(viewer, ui, outer_rect);
}

fn pane_supports_maximize(kind: InfoPaneKind) -> bool {
    matches!(
        kind,
        InfoPaneKind::ThreeD | InfoPaneKind::Dvh | InfoPaneKind::MlcView,
    )
}

fn draw_dvh_sort_button(viewer: &mut MprViewer, ui: &mut Ui, outer_rect: Rect) {
    const BTN_H: f32 = 22.0;
    const BTN_W: f32 = 36.0;
    const BTN_PAD: f32 = 6.0;
    const BTN_GAP: f32 = 4.0;
    let btn_rect = Rect::from_min_size(
        Pos2::new(
            outer_rect.max.x - BTN_H - BTN_PAD - BTN_GAP - BTN_W,
            outer_rect.min.y + BTN_PAD,
        ),
        Vec2::new(BTN_W, BTN_H),
    );
    let (label, tooltip) = if viewer.dvh_sort_alphabetical {
        ("Vol", "Sort by volume at cursor (largest first)")
    } else {
        ("A-Z", "Sort alphabetically by name")
    };
    let response = ui.put(
        btn_rect,
        egui::Button::new(RichText::new(label).size(10.0).color(TEXT_PRIMARY))
            .fill(TAB_IDLE_FILL)
            .stroke(Stroke::new(1.0, TAB_STROKE)),
    );
    if response.clicked() {
        viewer.dvh_sort_alphabetical = !viewer.dvh_sort_alphabetical;
    }
    response.on_hover_text(tooltip);
}

fn draw_maximize_button(viewer: &mut MprViewer, ui: &mut Ui, outer_rect: Rect) {
    let info_maximized = viewer.maximized_quadrant == Some(MaximizedQuadrant::InfoPane);
    // Show the button when the active pane supports maximize, or when the
    // info pane is already maximized (so the user always has a way to restore).
    if !pane_supports_maximize(viewer.active_info_pane) && !info_maximized {
        return;
    }

    const BTN_SIZE: f32 = 22.0;
    const BTN_PAD: f32 = 6.0;
    let btn_rect = Rect::from_min_size(
        Pos2::new(
            outer_rect.max.x - BTN_SIZE - BTN_PAD,
            outer_rect.min.y + BTN_PAD,
        ),
        Vec2::splat(BTN_SIZE),
    );
    let (label, tooltip) = if info_maximized {
        ("⊟", "Restore the four-quadrant layout")
    } else {
        ("⛶", "Maximize this pane to cover all four viewports")
    };
    let response = ui.put(
        btn_rect,
        egui::Button::new(RichText::new(label).size(14.0).color(TEXT_PRIMARY))
            .fill(TAB_IDLE_FILL)
            .stroke(Stroke::new(1.0, TAB_STROKE)),
    );
    let clicked = response.clicked();
    let hovered = response.hovered();
    if clicked || hovered {
        log::debug!(
            "[layout] info-pane button: hovered={hovered} clicked={clicked} active_pane={:?}",
            viewer.active_info_pane,
        );
    }
    if clicked {
        viewer.maximized_quadrant = if info_maximized {
            None
        } else {
            Some(MaximizedQuadrant::InfoPane)
        };
    }
    response.on_hover_text(tooltip);
}

fn plugin_for(kind: InfoPaneKind) -> &'static InfoPanePlugin {
    INFO_PANES
        .iter()
        .find(|plugin| plugin.kind == kind)
        .unwrap_or(&INFO_PANES[0])
}

fn pane_button_label(plugin: &InfoPanePlugin, viewer: &MprViewer) -> String {
    match plugin.kind {
        InfoPaneKind::RoiTable => format!("{} ({})", plugin.label, viewer.structures.len()),
        InfoPaneKind::Markers => {
            let n = viewer.markers.len() + viewer.geometry_items.len();
            if n > 0 { format!("{} ({n})", plugin.label) } else { plugin.label.to_owned() }
        }
        _ => plugin.label.to_owned(),
    }
}

fn show_loaded_instances(viewer: &mut MprViewer, ui: &mut Ui) {
    // Snapshot to avoid borrow conflicts when setting pending_open_instance.
    let instances: Vec<(String, String, String, String, String, String)> = viewer
        .loaded_instances
        .iter()
        .map(|r| (
            r.label.clone(),
            r.modality.clone(),
            r.study_uid.clone(),
            r.series_uid.clone(),
            r.sop_uid.clone(),
            r.sop_class_uid.clone(),
        ))
        .collect();

    let mut open_idx: Option<usize> = None;
    for (i, (label, _modality, _study, _series, sop_uid, _cls)) in instances.iter().enumerate() {
        let tail = &sop_uid[sop_uid.len().saturating_sub(8)..];
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).small().color(TEXT_PRIMARY));
            ui.label(RichText::new(format!("…{tail}")).small().monospace().color(TEXT_MUTED));
            if ui.small_button("View").clicked() {
                open_idx = Some(i);
            }
        });
    }

    if let Some(i) = open_idx {
        let (label, modality, study_uid, series_uid, sop_uid, sop_class_uid) = instances[i].clone();
        viewer.pending_open_instance = Some(super::types::LoadedInstanceRef {
            label,
            modality,
            study_uid,
            series_uid,
            sop_uid,
            sop_class_uid,
        });
    }
}

/// Format the first four characters of a raw DICOM TM string as `HH:MM`.
/// Returns an empty string when the value is too short or non-numeric.
fn format_dicom_time_hhmm(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 4 && s[..4].chars().all(|c| c.is_ascii_digit()) {
        format!("{}:{}", &s[0..2], &s[2..4])
    } else {
        String::new()
    }
}

fn show_patient_summary(viewer: &MprViewer, ui: &mut Ui) {
    let dim = TEXT_MUTED;
    let p = &viewer.patient;
    let has_patient_info = !p.name.is_empty()
        || !p.id.is_empty()
        || !p.birth_date.is_empty()
        || !p.sex.is_empty();

    if !has_patient_info && viewer.rt_bundle_info.is_none() {
        ui.label(RichText::new("No patient metadata loaded.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    egui::Grid::new("mpr_patient_grid")
        .num_columns(2)
        .spacing([6.0, 3.0])
        .show(ui, |ui| {
            if !p.name.is_empty() {
                ui.label(RichText::new("Name").color(dim).small());
                ui.label(RichText::new(format_patient_name(&p.name)).small().color(TEXT_PRIMARY));
                ui.end_row();
            }
            if !p.id.is_empty() {
                ui.label(RichText::new("ID").color(dim).small());
                ui.label(RichText::new(&p.id).small().color(TEXT_PRIMARY));
                ui.end_row();
            }
            if !p.birth_date.is_empty() {
                ui.label(RichText::new("DOB").color(dim).small());
                ui.label(RichText::new(format_dicom_date(&p.birth_date)).small().color(TEXT_PRIMARY));
                ui.end_row();
            }
            if !p.sex.is_empty() {
                ui.label(RichText::new("Sex").color(dim).small());
                ui.label(RichText::new(&p.sex).small().color(TEXT_PRIMARY));
                ui.end_row();
            }

            if let Some(info) = &viewer.rt_bundle_info {
                if !info.label.is_empty() {
                    ui.label(RichText::new("Plan").color(dim).small());
                    ui.label(RichText::new(&info.label).small().color(TEXT_PRIMARY));
                    ui.end_row();
                }
                let date_str = format_dicom_date(&info.date);
                let time_str = format_dicom_time_hhmm(&info.time);
                let datetime = match (date_str.is_empty(), time_str.is_empty()) {
                    (false, false) => format!("{date_str} {time_str}"),
                    (false, true)  => date_str,
                    (true,  false) => time_str,
                    (true,  true)  => String::new(),
                };
                if !datetime.is_empty() {
                    ui.label(RichText::new("Date").color(dim).small());
                    ui.label(RichText::new(datetime).small().color(TEXT_PRIMARY));
                    ui.end_row();
                }
            } else if let Some(desc) = &viewer.series_description {
                ui.label(RichText::new("Series").color(dim).small());
                ui.label(RichText::new(desc).small().color(TEXT_PRIMARY));
                ui.end_row();
                let date_str = format_dicom_date(&viewer.series_date);
                let time_str = format_dicom_time_hhmm(&viewer.series_time);
                let datetime = match (date_str.is_empty(), time_str.is_empty()) {
                    (false, false) => format!("{date_str} {time_str}"),
                    (false, true)  => date_str,
                    (true,  false) => time_str,
                    (true,  true)  => String::new(),
                };
                if !datetime.is_empty() {
                    ui.label(RichText::new("Date").color(dim).small());
                    ui.label(RichText::new(datetime).small().color(TEXT_PRIMARY));
                    ui.end_row();
                }
            }
        });
}

fn show_cursor_coordinates(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    let Some((nz, ny, nx)) = vol_dims else {
        ui.label(RichText::new("No volume loaded.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    let (dz, dy, dx) = spacing;
    let iop    = viewer.iop_or_identity();
    let origin = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
    let lps = voxel_to_patient(iop, origin, spacing, viewer.cursor.x, viewer.cursor.y, viewer.cursor.z);
    let mut x_mm = lps[0];
    let mut y_mm = lps[1];
    let mut z_mm = lps[2];

    let step = dx.min(dy).min(dz).max(0.1);
    ui.scope(|ui| {
        ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
        ui.horizontal(|ui| {
            ui.label(RichText::new("X").color(TEXT_SECONDARY).small());
            if ui.add(egui::DragValue::new(&mut x_mm).speed(step)).changed() {
                if let Some((vx, vy, vz)) = patient_to_voxel_unclamped(iop, origin, spacing, [x_mm, y_mm, z_mm]) {
                    viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                    viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                    viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                    dirty.mark_all();
                }
            }
            ui.label(RichText::new("Y").color(TEXT_SECONDARY).small());
            if ui.add(egui::DragValue::new(&mut y_mm).speed(step)).changed() {
                if let Some((vx, vy, vz)) = patient_to_voxel_unclamped(iop, origin, spacing, [x_mm, y_mm, z_mm]) {
                    viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                    viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                    viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                    dirty.mark_all();
                }
            }
            ui.label(RichText::new("Z").color(TEXT_SECONDARY).small());
            if ui.add(egui::DragValue::new(&mut z_mm).speed(step)).changed() {
                if let Some((vx, vy, vz)) = patient_to_voxel_unclamped(iop, origin, spacing, [x_mm, y_mm, z_mm]) {
                    viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                    viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                    viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                    dirty.mark_all();
                }
            }
        });
    });
}

fn render_dose_wash(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    let Some(ov) = viewer.overlays.iter_mut().find(|overlay| overlay.visible) else {
        ui.label(RichText::new("No visible dose overlay.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    let mut changed = false;
    let max_gy = ov.display_range.1;

    egui::Grid::new("dose_stops_grid")
        .num_columns(2)
        .spacing([6.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            ui.label(RichText::new("Dose (Gy)").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("Colour").small().color(TEXT_SECONDARY));
            ui.end_row();

            for stop in ov.dose_stops.iter_mut().rev() {
                ui.scope(|ui| {
                    ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
                    if ui.add(
                        egui::DragValue::new(&mut stop.dose_gy)
                            .speed(0.1)
                            .suffix(" Gy")
                            .range(0.0..=max_gy),
                    ).changed() {
                        changed = true;
                    }
                });
                if egui::color_picker::color_edit_button_srgba(
                    ui,
                    &mut stop.color,
                    egui::color_picker::Alpha::Opaque,
                ).changed() {
                    changed = true;
                }
                ui.end_row();
            }
        });

    if changed {
        dirty.mark_all();
        viewer.invalidate_bev();
    }
}

fn render_registration_overlay(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    if viewer.reg_secondary.is_none() {
        ui.label(RichText::new("No registration overlay loaded.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    let mut changed = false;
    const BLUE_COL: Color32 = Color32::from_rgb(0, 90, 255);
    const AMBER_COL: Color32 = Color32::from_rgb(255, 191, 0);

    ui.horizontal(|ui| {
        ui.label(RichText::new("■").color(BLUE_COL).small());
        ui.label(RichText::new("WC").small());
        if ui.add(egui::DragValue::new(&mut viewer.window_center).speed(1.0)).changed() {
            changed = true;
        }
        ui.label(RichText::new("WW").small());
        if ui.add(
            egui::DragValue::new(&mut viewer.window_width)
                .speed(1.0)
                .range(1.0..=f64::MAX),
        ).changed() {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(RichText::new("■").color(AMBER_COL).small());
        ui.label(RichText::new("WC").small());
        if ui.add(egui::DragValue::new(&mut viewer.reg_secondary_wc).speed(1.0)).changed() {
            changed = true;
        }
        ui.label(RichText::new("WW").small());
        if ui.add(
            egui::DragValue::new(&mut viewer.reg_secondary_ww)
                .speed(1.0)
                .range(1.0..=f64::MAX),
        ).changed() {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui.checkbox(&mut viewer.reg_show_primary, "").changed() {
            changed = true;
        }
        ui.label(RichText::new("■").color(BLUE_COL).small());
        if ui.add(
            egui::Slider::new(&mut viewer.reg_blend, 0.0..=1.0)
                .show_value(false)
                .clamping(egui::SliderClamping::Always),
        ).changed() {
            changed = true;
        }
        ui.label(RichText::new("■").color(AMBER_COL).small());
        if ui.checkbox(&mut viewer.reg_show_secondary, "").changed() {
            changed = true;
        }
    });

    if changed {
        dirty.mark_all();
    }
}

fn render_roi_table_compact(viewer: &mut MprViewer, ui: &mut Ui, dirty: &mut PaneDirtyFlags) {
    if viewer.structures.is_empty() {
        ui.label(
            RichText::new("No ROIs loaded.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    if viewer.structure_dvh_selected.len() != viewer.structures.len() {
        viewer
            .structure_dvh_selected
            .resize(viewer.structures.len(), false);
    }

    // Extract display data up-front so the egui closures below don't need to
    // borrow `viewer` while it is also borrowed by mutation vecs.
    struct RowSnapshot {
        color: egui::Color32,
        name: String,
        type_str: String,
        visible: bool,
        dvh_sel: bool,
        vol_text: String,
    }
    let snapshots: Vec<RowSnapshot> = viewer
        .structures
        .iter()
        .enumerate()
        .map(|(i, roi)| {
            let deferred = viewer
                .structure_deferred_large
                .get(i)
                .copied()
                .unwrap_or(false);
            let vol_text = match viewer.structure_volume_mm3.get(i).and_then(|v| *v) {
                Some(v) => format!("{:.1} cm³", v / 1000.0),
                None if deferred && !roi.visible => "(deferred)".to_owned(),
                None => String::new(),
            };
            RowSnapshot {
                color: roi.color,
                name: roi.name.clone(),
                type_str: roi.interpreted_type.clone(),
                visible: roi.visible,
                dvh_sel: viewer.structure_dvh_selected.get(i).copied().unwrap_or(false),
                vol_text,
            }
        })
        .collect();

    let n = snapshots.len();
    let mut vis_changes: Vec<Option<bool>> = vec![None; n];
    let mut dvh_changes: Vec<Option<bool>> = vec![None; n];

    for (i, snap) in snapshots.iter().enumerate() {
        let id = ui.make_persistent_id(("roi_compact", i));
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
            .show_header(ui, |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                ui.painter().rect_filled(rect, 2.0, snap.color);
                ui.label(RichText::new(&snap.name).small().color(TEXT_PRIMARY));
                if !snap.type_str.is_empty() {
                    ui.label(RichText::new(&snap.type_str).small().color(TEXT_MUTED));
                }
            })
            .body(|ui| {
                ui.horizontal(|ui| {
                    let mut v = snap.visible;
                    if ui
                        .checkbox(&mut v, RichText::new("Visible").small())
                        .changed()
                    {
                        vis_changes[i] = Some(v);
                    }
                    let mut d = snap.dvh_sel;
                    if ui
                        .checkbox(&mut d, RichText::new("DVH").small())
                        .changed()
                    {
                        dvh_changes[i] = Some(d);
                    }
                });
                if !snap.vol_text.is_empty() {
                    ui.label(
                        RichText::new(&snap.vol_text).small().color(TEXT_MUTED),
                    );
                }
            });
    }

    // Apply mutations after all closures have returned.
    let mut any_vis = false;
    for (i, change) in vis_changes.into_iter().enumerate() {
        if let Some(v) = change {
            viewer.structures[i].visible = v;
            if let Some(t) = viewer.structure_visibility_touched.get_mut(i) {
                *t = true;
            }
            any_vis = true;
        }
    }
    for (i, change) in dvh_changes.into_iter().enumerate() {
        if let Some(v) = change {
            if let Some(sel) = viewer.structure_dvh_selected.get_mut(i) {
                *sel = v;
            }
        }
    }
    if any_vis {
        viewer.request_structure_cache_rebuild();
        dirty.mark_all();
    }
}

fn render_roi_table(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    if viewer.structures.is_empty() {
        ui.label(RichText::new("No ROIs loaded.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    if viewer.structure_dvh_selected.len() != viewer.structures.len() {
        viewer.structure_dvh_selected
            .resize(viewer.structures.len(), false);
    }

    let mut any_changed = false;
    egui::Grid::new("roi_rows")
        .num_columns(6)
        .spacing([6.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            ui.label(RichText::new(" ").small().color(TEXT_SECONDARY));
            ui.label(RichText::new(" ").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("DVH").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("Name").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("Type").small().color(TEXT_SECONDARY));
            ui.label(RichText::new("Volume (cm^3)").small().color(TEXT_SECONDARY));
            ui.end_row();

            for (i, roi) in viewer.structures.iter_mut().enumerate() {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
                ui.painter().rect_filled(rect, 1.0, roi.color);

                let mut vis = roi.visible;
                if ui.checkbox(&mut vis, "").changed() {
                    roi.visible = vis;
                    if let Some(touched) = viewer.structure_visibility_touched.get_mut(i) {
                        *touched = true;
                    }
                    any_changed = true;
                }

                if let Some(sel) = viewer.structure_dvh_selected.get_mut(i) {
                    ui.checkbox(sel, "")
                        .on_hover_text("Include this ROI in the DVH plot");
                } else {
                    ui.label("");
                }

                ui.label(RichText::new(&roi.name).small().color(TEXT_PRIMARY));

                let mut type_text = if roi.interpreted_type.is_empty() {
                    "(n/a)".to_owned()
                } else {
                    roi.interpreted_type.clone()
                };
                if viewer.structure_deferred_large.get(i).copied().unwrap_or(false) && !roi.visible {
                    type_text.push_str(" [deferred]");
                }
                ui.label(RichText::new(type_text).small().color(TEXT_MUTED));

                let vol_text = match viewer.structure_volume_mm3.get(i).and_then(|v| *v) {
                    Some(v) => format!("{:.2}", v / 1000.0),
                    None if viewer.structure_deferred_large.get(i).copied().unwrap_or(false) && !roi.visible => {
                        "deferred".to_owned()
                    }
                    None => "-".to_owned(),
                };
                ui.label(RichText::new(vol_text).small().color(TEXT_MUTED));
                ui.end_row();
            }
        });

    if any_changed {
        viewer.request_structure_cache_rebuild();
        dirty.mark_all();
    }

    ui.add_space(8.0);
    if let Some((done, total)) = viewer.structure_build_progress {
        if total > 0 {
            let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(format!("Preparing contour cache… ROI {done} / {total}"))
                    .animate(done < total),
            );
        } else {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label(RichText::new("Preparing contour cache…").small().color(TEXT_SECONDARY));
            });
        }
    }
}

/// Renders the [Point] / [Distance] / [Angle] tool-selector buttons and an
/// optional in-progress hint line. Shared between compact and full geometry panels.
fn render_geometry_tool_buttons(viewer: &mut MprViewer, ui: &mut Ui) {
    use super::types::{AnglePhase, DistancePhase, GeometryTool};

    let is_distance = matches!(viewer.active_geometry_tool, GeometryTool::Distance(_));
    let is_angle    = matches!(viewer.active_geometry_tool, GeometryTool::Angle(_));
    let is_none     = matches!(viewer.active_geometry_tool, GeometryTool::None);

    ui.horizontal(|ui| {
        let make_btn = |label: &str, active: bool| {
            egui::Button::new(
                RichText::new(label).size(11.0).color(TEXT_PRIMARY),
            )
            .fill(if active { TAB_ACTIVE_FILL } else { TAB_IDLE_FILL })
            .stroke(egui::Stroke::new(1.0, TAB_STROKE))
        };

        if ui.add(make_btn("Point", is_none))
            .on_hover_text("Double-click in a viewport to place a point marker")
            .clicked()
        {
            viewer.active_geometry_tool = GeometryTool::None;
        }

        if ui.add(make_btn("Distance", is_distance))
            .on_hover_text("Click two points in a viewport to measure distance")
            .clicked()
        {
            viewer.active_geometry_tool = if is_distance {
                GeometryTool::None
            } else {
                GeometryTool::Distance(DistancePhase::WaitingFirst)
            };
        }

        if ui.add(make_btn("Angle", is_angle))
            .on_hover_text("Click three points in a viewport to measure an angle")
            .clicked()
        {
            viewer.active_geometry_tool = if is_angle {
                GeometryTool::None
            } else {
                GeometryTool::Angle(AnglePhase::WaitingFirst)
            };
        }
    });

    let hint = match &viewer.active_geometry_tool {
        GeometryTool::Distance(DistancePhase::WaitingFirst)      => Some("Click first point"),
        GeometryTool::Distance(DistancePhase::WaitingSecond(_))  => Some("Click second point"),
        GeometryTool::Angle(AnglePhase::WaitingFirst)            => Some("Click first arm point"),
        GeometryTool::Angle(AnglePhase::WaitingSecond(_))        => Some("Click vertex"),
        GeometryTool::Angle(AnglePhase::WaitingThird(_, _))      => Some("Click second arm point"),
        _                                                         => None,
    };
    if let Some(hint) = hint {
        ui.label(RichText::new(hint).small().italics().color(TEXT_MUTED));
    }
}

fn render_geometry_compact(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    use super::types::GeometryItem;
    use super::MarkerKind;

    render_geometry_tool_buttons(viewer, ui);
    ui.add_space(4.0);

    if viewer.markers.is_empty() && viewer.geometry_items.is_empty() {
        ui.label(
            RichText::new("No measurements placed.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    // ── Point markers ─────────────────────────────────────────────────────────
    struct MarkerSnap {
        x: f32, y: f32, z: f32,
        hu: f32,
        dose_gy: Option<f32>,
        desc: String,
        deletable: bool,
    }
    let snaps: Vec<MarkerSnap> = viewer.markers.iter().map(|m| MarkerSnap {
        x: m.x_mm, y: m.y_mm, z: m.z_mm,
        hu: m.hu,
        dose_gy: m.dose_gy,
        desc: match &m.kind {
            MarkerKind::Isocenter(n) => format!("Isocenter {n}"),
            MarkerKind::UserDefined  => "user-defined".to_owned(),
        },
        deletable: matches!(m.kind, MarkerKind::UserDefined),
    }).collect();

    let mut to_jump:          Option<usize> = None;
    let mut to_delete_marker: Option<usize> = None;

    for (i, snap) in snaps.iter().enumerate() {
        let id = ui.make_persistent_id(("marker_compact", i));
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
            .show_header(ui, |ui| {
                ui.label(
                    RichText::new(format!("({:.1}, {:.1}, {:.1})", snap.x, snap.y, snap.z))
                        .small()
                        .color(TEXT_PRIMARY),
                );
                ui.label(RichText::new(&snap.desc).small().color(TEXT_MUTED));
                if ui.small_button("View").clicked() {
                    to_jump = Some(i);
                }
            })
            .body(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("HU: {:.0}", snap.hu)).small().color(TEXT_MUTED));
                    if let Some(dose) = snap.dose_gy {
                        ui.label(
                            RichText::new(format!("{:.3} Gy", dose))
                                .small()
                                .color(TEXT_MUTED),
                        );
                    }
                });
                if snap.deletable && ui.small_button("×").clicked() {
                    to_delete_marker = Some(i);
                }
            });
    }

    if let Some(i) = to_delete_marker {
        viewer.markers.remove(i);
        dirty.mark_all();
    }
    if let Some(i) = to_jump {
        if let Some((nz, ny, nx)) = vol_dims {
            let snap   = &snaps[i];
            let iop    = viewer.iop_or_identity();
            let origin = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
            if let Some((vx, vy, vz)) = patient_to_voxel_unclamped(iop, origin, spacing, [snap.x, snap.y, snap.z]) {
                viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                dirty.mark_all();
            }
        }
    }

    // ── Distance / Angle items ────────────────────────────────────────────────
    let mut to_delete_geom: Option<usize> = None;
    for (i, item) in viewer.geometry_items.iter().enumerate() {
        ui.horizontal(|ui| {
            match item {
                GeometryItem::Distance { p1, p2 } => {
                    let d = [p2[0]-p1[0], p2[1]-p1[1], p2[2]-p1[2]];
                    let dist = (d[0]*d[0] + d[1]*d[1] + d[2]*d[2]).sqrt();
                    ui.label(
                        RichText::new(format!("Distance: {dist:.1} mm"))
                            .small()
                            .color(Color32::from_rgb(0, 210, 255)),
                    );
                }
                GeometryItem::Angle { arm1, apex, arm2 } => {
                    let v1 = [arm1[0]-apex[0], arm1[1]-apex[1], arm1[2]-apex[2]];
                    let v2 = [arm2[0]-apex[0], arm2[1]-apex[1], arm2[2]-apex[2]];
                    let n1 = super::geometry::normalize3(v1);
                    let n2 = super::geometry::normalize3(v2);
                    let angle = super::geometry::dot3(n1, n2).clamp(-1.0, 1.0).acos().to_degrees();
                    ui.label(
                        RichText::new(format!("Angle: {angle:.1}°"))
                            .small()
                            .color(Color32::from_rgb(0, 210, 255)),
                    );
                }
            }
            if ui.small_button("×").clicked() {
                to_delete_geom = Some(i);
            }
        });
    }
    if let Some(i) = to_delete_geom {
        viewer.geometry_items.remove(i);
        dirty.mark_all();
    }
}

fn render_geometry(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    use super::types::GeometryItem;
    use super::MarkerKind;

    render_geometry_tool_buttons(viewer, ui);
    ui.add_space(4.0);

    if viewer.markers.is_empty() && viewer.geometry_items.is_empty() {
        ui.label(RichText::new("No measurements placed.").small().italics().color(TEXT_SECONDARY));
        return;
    }

    // ── Point markers table ───────────────────────────────────────────────────
    if !viewer.markers.is_empty() {
        let show_dose_col = viewer.markers.iter().any(|m| m.dose_gy.is_some());
        let ncols = if show_dose_col { 8 } else { 7 };

        egui::Grid::new("marker_header")
            .num_columns(ncols)
            .spacing([4.0, 2.0])
            .show(ui, |ui| {
                for header in ["X mm", "Y mm", "Z mm", "HU"] {
                    ui.label(RichText::new(header).color(TEXT_SECONDARY).small());
                }
                if show_dose_col {
                    ui.label(RichText::new("Gy").color(TEXT_SECONDARY).small());
                }
                ui.label(RichText::new("Description").color(TEXT_SECONDARY).small());
                ui.label(RichText::new("").small());
                ui.label(RichText::new("").small());
                ui.end_row();
            });

        type MarkerRow = (f32, f32, f32, f32, Option<f32>, String, bool);
        let marker_data: Vec<MarkerRow> = viewer.markers.iter().map(|m| {
            let desc = match &m.kind {
                MarkerKind::Isocenter(n) => format!("Isocenter {n}"),
                MarkerKind::UserDefined  => "user-defined".to_owned(),
            };
            let deletable = matches!(m.kind, MarkerKind::UserDefined);
            (m.x_mm, m.y_mm, m.z_mm, m.hu, m.dose_gy, desc, deletable)
        }).collect();

        let mut to_delete: Option<usize> = None;
        let mut to_jump:   Option<usize> = None;
        egui::Grid::new("marker_rows")
            .num_columns(ncols)
            .spacing([4.0, 2.0])
            .striped(true)
            .show(ui, |ui| {
                for (i, (x, y, z, hu, dose, desc, deletable)) in marker_data.iter().enumerate() {
                    let responses = [
                        ui.add(egui::Label::new(RichText::new(format!("{x:.1}")).small()).sense(Sense::click())),
                        ui.add(egui::Label::new(RichText::new(format!("{y:.1}")).small()).sense(Sense::click())),
                        ui.add(egui::Label::new(RichText::new(format!("{z:.1}")).small()).sense(Sense::click())),
                        ui.add(egui::Label::new(RichText::new(format!("{hu:.0}")).small()).sense(Sense::click())),
                    ];
                    if show_dose_col {
                        let dose_text = match dose {
                            Some(v) => format!("{v:.3}"),
                            None    => "—".to_owned(),
                        };
                        ui.label(RichText::new(dose_text).small());
                    }
                    ui.label(RichText::new(desc.as_str()).small().color(TEXT_MUTED));
                    if ui.small_button("View").clicked() {
                        to_jump = Some(i);
                    }
                    if *deletable {
                        if ui.small_button("×").clicked() {
                            to_delete = Some(i);
                        }
                    } else {
                        ui.label(RichText::new("").small());
                    }
                    if responses.iter().any(|r| r.double_clicked()) {
                        to_jump = Some(i);
                    }
                    ui.end_row();
                }
            });

        if let Some(i) = to_delete {
            viewer.markers.remove(i);
            dirty.mark_all();
        }
        if let Some(i) = to_jump {
            if let Some((nz, ny, nx)) = vol_dims {
                let (x, y, z, _, _, _, _) = marker_data[i];
                let iop    = viewer.iop_or_identity();
                let origin = viewer.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);
                if let Some((vx, vy, vz)) = patient_to_voxel_unclamped(iop, origin, spacing, [x, y, z]) {
                    viewer.cursor.x = vx.clamp(0.0, nx.saturating_sub(1) as f32);
                    viewer.cursor.y = vy.clamp(0.0, ny.saturating_sub(1) as f32);
                    viewer.cursor.z = vz.clamp(0.0, nz.saturating_sub(1) as f32);
                    dirty.mark_all();
                }
            }
        }
    }

    // ── Distance / Angle items ────────────────────────────────────────────────
    if !viewer.geometry_items.is_empty() {
        if !viewer.markers.is_empty() {
            ui.add_space(4.0);
            ui.separator();
        }

        let geom_color = Color32::from_rgb(0, 210, 255);
        let mut to_delete_geom: Option<usize> = None;

        egui::Grid::new("geom_rows")
            .num_columns(3)
            .spacing([4.0, 2.0])
            .striped(true)
            .show(ui, |ui| {
                for (i, item) in viewer.geometry_items.iter().enumerate() {
                    match item {
                        GeometryItem::Distance { p1, p2 } => {
                            let d = [p2[0]-p1[0], p2[1]-p1[1], p2[2]-p1[2]];
                            let dist = (d[0]*d[0] + d[1]*d[1] + d[2]*d[2]).sqrt();
                            ui.label(RichText::new("Distance").small().color(TEXT_MUTED));
                            ui.label(
                                RichText::new(format!("{dist:.1} mm"))
                                    .small()
                                    .color(geom_color),
                            );
                        }
                        GeometryItem::Angle { arm1, apex, arm2 } => {
                            let v1 = [arm1[0]-apex[0], arm1[1]-apex[1], arm1[2]-apex[2]];
                            let v2 = [arm2[0]-apex[0], arm2[1]-apex[1], arm2[2]-apex[2]];
                            let n1 = super::geometry::normalize3(v1);
                            let n2 = super::geometry::normalize3(v2);
                            let angle = super::geometry::dot3(n1, n2).clamp(-1.0, 1.0).acos().to_degrees();
                            ui.label(RichText::new("Angle").small().color(TEXT_MUTED));
                            ui.label(
                                RichText::new(format!("{angle:.1}°"))
                                    .small()
                                    .color(geom_color),
                            );
                        }
                    }
                    if ui.small_button("×").clicked() {
                        to_delete_geom = Some(i);
                    }
                    ui.end_row();
                }
            });

        if let Some(i) = to_delete_geom {
            viewer.geometry_items.remove(i);
            dirty.mark_all();
        }
    }
}

fn render_mlc_view(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    use super::bev;

    let Some(vol) = viewer.volume.as_ref().map(Arc::clone) else {
        ui.label(RichText::new("No image volume.").small().italics().color(TEXT_SECONDARY));
        return;
    };
    if viewer.rt_plan.is_none() {
        ui.label(RichText::new("No RT Plan.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    let Some(beam) = viewer.active_beam().cloned() else {
        ui.label(RichText::new("No beam selected.").small().italics().color(TEXT_SECONDARY));
        return;
    };

    let iop = viewer.iop_or_identity();
    let cp_idx = viewer.bev_state.active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = beam.control_points[cp_idx].clone();
    let iso_center = bev::beam_reference_isocenter(&beam, &vol, iop);
    let projection = bev::compute_bev_projection(&vol, iop, &cp, Some(iso_center), None);

    // Jaws: use current CP, fall back to first CP that has the data.
    let jaws_x = cp.jaws_x_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_x_mm));
    let jaws_y = cp.jaws_y_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_y_mm));

    // View extent driven by MLC boundaries and jaws.
    let mlc_max = beam.mlc.as_ref()
        .map(|m| m.leaf_boundaries_mm.iter().cloned().fold(0.0f32, |a, b| a.max(b.abs())))
        .unwrap_or(100.0);
    let jaw_max = [
        jaws_x.map(|j| j[0].abs().max(j[1].abs())),
        jaws_y.map(|j| j[0].abs().max(j[1].abs())),
    ]
    .iter()
    .flatten()
    .cloned()
    .fold(0.0f32, f32::max);
    let base_extent = mlc_max.max(jaw_max).max(50.0) * 1.15;
    let mlc_zoom = viewer.bev_state.mlc_view_zoom;
    let view_extent = (base_extent / mlc_zoom.max(0.01)).max(5.0);

    // iso_center_mm is in absolute patient LPS space.  Structure masks store
    // coordinates shifted by vol.origin (origin-relative), so we must subtract
    // vol.origin before sampling the occupancy lattice.
    let vol_origin = vol.origin;
    let iso = {
        let a = projection.iso_center_mm;
        [a[0] - vol_origin[0], a[1] - vol_origin[1], a[2] - vol_origin[2]]
    };
    // Pre-collimation beam-frame axes: anatomy is sampled in this frame so
    // structures appear in their natural orientation.  The BLD field aperture
    // (leaves / jaws) is then drawn rotated by the collimator angle so the
    // 45° BLD rotation is visually obvious.
    let right_beam = projection.right_beam;
    let up_beam    = projection.up_beam;
    let coll_deg   = projection.collimator_angle_deg;
    let coll_rad   = coll_deg.to_radians();
    let cos_c      = coll_rad.cos();
    let sin_c      = coll_rad.sin();

    // Snapshot beam/CP info for the overlay label.
    let cp_count    = beam.control_points.len();
    let gantry_deg  = cp.gantry_angle_deg;
    let support_deg = cp.patient_support_angle_deg;
    let mlc_def     = beam.mlc.clone();
    let mlc_positions = cp.mlc_leaf_positions_mm.clone();

    // Allocate the full available content rect.
    let rect = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    if rect.width() < 4.0 || rect.height() < 4.0 {
        return;
    }

    // ── Beam-plane oblique MPR texture (background) ──────────────────────────
    // Render at max(w,h) with a proportionally larger extent so the image fills
    // the full rect rather than leaving dark strips beside a min-side square.
    // The painter is already clipped to rect, so the oversize square is trimmed.
    let min_side = rect.width().min(rect.height());
    let max_side = rect.width().max(rect.height());
    let tex_view_extent = view_extent * max_side / min_side;
    let side_px = max_side as usize;
    viewer.ensure_beam_plane_texture(ui.ctx(), side_px, tex_view_extent);

    painter.rect_filled(rect, 0.0, Color32::from_gray(8));
    if let Some(tex) = viewer.bev_state.beam_plane_tex.as_ref().map(|t| t.id()) {
        let tex_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(max_side));
        let uv = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        painter.image(tex, tex_rect, uv, Color32::WHITE);
    }

    let scale = rect.width().min(rect.height()) / (2.0 * view_extent);
    if scale <= 0.0 {
        return;
    }
    let cx = rect.center().x;
    let cy = rect.center().y;

    // Coordinate transforms: beam (u_mm, v_mm) ↔ screen pixels.
    let to_screen = move |u_mm: f32, v_mm: f32| -> Pos2 {
        Pos2::new(cx + u_mm * scale, cy - v_mm * scale)
    };
    let hover_pos = ui.input(|i| i.pointer.hover_pos()).filter(|p| rect.contains(*p));

    // ── Structure contours: beam-plane cross-section from voxel volume ───────
    // Sample the 3-D occupancy mask on a 2-D grid in the beam's isocenter
    // plane.  The masks are built in the background while the user works in
    // the MPR view, so they are ready by the time the MLC tab is opened.
    // Nothing is drawn for structures whose mask isn't ready yet.
    for (si, structure) in viewer.structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        let Some(mesh) = viewer.structure_masks
            .as_ref()
            .and_then(|m| m.per_structure.get(si))
            .and_then(|o| o.as_ref())
        else {
            continue;
        };
        let _ = view_extent;
        for (a, b) in structure_cache::beam_plane_boundary_segments(
            mesh, iso, right_beam, up_beam,
        ) {
            painter.line_segment(
                [to_screen(a[0], a[1]), to_screen(b[0], b[1])],
                Stroke::new(1.5, structure.color),
            );
        }
    }

    let hovered_tooltip = crate::ui::mlc_view::paint_mlc_aperture(
        &painter, rect, hover_pos,
        jaws_x, jaws_y,
        mlc_def.as_ref(), mlc_positions.as_deref(),
        cos_c, sin_c, scale,
    );

    // ── Info overlay (top-left) ───────────────────────────────────────────────
    painter.text(
        rect.min + Vec2::new(6.0, 4.0),
        Align2::LEFT_TOP,
        format!(
            "CP {}/{} | G:{:.1}° C:{:.1}° T:{:.1}°",
            cp_idx + 1, cp_count, gantry_deg, coll_deg, support_deg
        ),
        FontId::monospace(10.0),
        Color32::from_gray(170),
    );

    // ── Hover tooltip ─────────────────────────────────────────────────────────
    if let Some((pos, text)) = hovered_tooltip {
        let galley = painter.layout_no_wrap(
            text,
            FontId::proportional(11.0),
            Color32::WHITE,
        );
        let tl = Pos2::new(
            (pos.x + 14.0).min(rect.max.x - galley.size().x - 10.0),
            (pos.y - galley.size().y - 8.0).max(rect.min.y + 4.0),
        );
        let bg = Rect::from_min_size(tl, galley.size() + Vec2::splat(6.0));
        painter.rect_filled(bg, 3.0, Color32::from_rgba_unmultiplied(20, 20, 20, 220));
        painter.rect_stroke(
            bg,
            3.0,
            Stroke::new(0.5, Color32::from_gray(90)),
            egui::StrokeKind::Outside,
        );
        painter.galley(bg.min + Vec2::splat(3.0), galley, Color32::WHITE);
    }

    // ── Border ────────────────────────────────────────────────────────────────
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, TAB_STROKE),
        egui::StrokeKind::Outside,
    );

    // ── Input: plain scroll = step control point, Ctrl+scroll = zoom ─────────
    let (ctrl_delta, plain_delta) = ui.input(|i| {
        if !response.hovered() {
            return (0.0f32, 0.0f32);
        }
        i.events.iter().fold((0.0, 0.0), |(c, p), e| match e {
            egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.ctrl => {
                (c + delta.y, p)
            }
            egui::Event::MouseWheel { delta, modifiers, .. } if !modifiers.ctrl => {
                (c, p + delta.y)
            }
            _ => (c, p),
        })
    });
    if plain_delta != 0.0 && cp_count > 1 {
        let step = if plain_delta > 0.0 { -1 } else { 1 };
        viewer.step_bev_control_point(step);
        ui.ctx().request_repaint();
    }
    if ctrl_delta != 0.0 {
        viewer.bev_state.mlc_view_zoom =
            (mlc_zoom * (1.0 + ctrl_delta.signum() * 0.1)).clamp(0.1, 20.0);
        viewer.bev_state.beam_plane_dirty = true;
        ui.ctx().request_repaint();
    }
}

fn render_bev_dummy(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    if viewer.volume.is_none() {
        ui.label(RichText::new("No image volume available for BEV rendering.").small().italics().color(TEXT_SECONDARY));
        return;
    }
    let Some(beam) = viewer.active_beam().cloned() else {
        ui.label(RichText::new("No beam selected.").small().italics().color(TEXT_SECONDARY));
        return;
    };
    let cp_index = viewer
        .bev_state
        .active_control_point
        .min(beam.control_points.len().saturating_sub(1));
    let cp = beam.control_points[cp_index].clone();

    let bev_side = ui.available_width().clamp(180.0, 420.0);
    viewer.ensure_bev_texture(ui.ctx(), bev_side.round() as usize);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(bev_side), Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::BLACK);
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0, TAB_STROKE), egui::StrokeKind::Outside);

    if let Some(tex) = &viewer.bev_state.tex {
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Rendering BEV…",
            egui::FontId::proportional(14.0),
            TEXT_SECONDARY,
        );
    }

    draw_bev_overlay(&painter, rect, &beam, &cp, viewer.bev_state.extent_mm.max(1.0));

    if response.dragged_by(egui::PointerButton::Secondary) {
        let delta = ui.input(|i| i.pointer.delta());
        viewer.adjust_bev_windowing(delta.x, delta.y);
        ui.ctx().request_repaint();
    }

    let (ctrl_scroll_delta, plain_scroll_delta) = ui.input(|i| {
        if !response.hovered() {
            return (0.0, 0.0);
        }
        i.events.iter().fold((0.0, 0.0), |(ctrl_sum, plain_sum), event| match event {
            egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.ctrl => {
                (ctrl_sum + delta.y, plain_sum)
            }
            egui::Event::MouseWheel { delta, modifiers, .. } if !modifiers.ctrl => {
                (ctrl_sum, plain_sum + delta.y)
            }
            _ => (ctrl_sum, plain_sum),
        })
    });
    if ctrl_scroll_delta != 0.0 {
        viewer.zoom_bev(ctrl_scroll_delta.signum());
        ui.ctx().request_repaint();
    } else if plain_scroll_delta != 0.0 && beam.control_points.len() > 1 {
        let step = if plain_scroll_delta > 0.0 { -1 } else { 1 };
        viewer.step_bev_control_point(step);
        ui.ctx().request_repaint();
    }
}

fn draw_bev_overlay(
    painter: &egui::Painter,
    rect: Rect,
    beam: &crate::model::RtPlanBeam,
    cp: &crate::model::RtControlPoint,
    extent_mm: f32,
) {
    let to_screen = |u_mm: f32, v_mm: f32| -> Pos2 {
        let x = rect.left() + ((u_mm / extent_mm) + 1.0) * 0.5 * rect.width();
        let y = rect.top() + (1.0 - ((v_mm / extent_mm) + 1.0) * 0.5) * rect.height();
        Pos2::new(x, y)
    };

    let center = to_screen(0.0, 0.0);
    painter.line_segment(
        [Pos2::new(center.x - 6.0, center.y), Pos2::new(center.x + 6.0, center.y)],
        Stroke::new(1.0, Color32::from_rgb(255, 220, 0)),
    );
    painter.line_segment(
        [Pos2::new(center.x, center.y - 6.0), Pos2::new(center.x, center.y + 6.0)],
        Stroke::new(1.0, Color32::from_rgb(255, 220, 0)),
    );

    if let (Some(jx), Some(jy)) = (cp.jaws_x_mm, cp.jaws_y_mm) {
        let jaw_rect = Rect::from_min_max(to_screen(jx[0], jy[1]), to_screen(jx[1], jy[0]));
        painter.rect_stroke(
            jaw_rect,
            0.0,
            Stroke::new(1.5, Color32::from_rgb(255, 200, 80)),
            egui::StrokeKind::Outside,
        );
    }

    let Some(mlc) = &beam.mlc else { return; };
    let Some(positions) = &cp.mlc_leaf_positions_mm else { return; };

    let pairs = (positions.len() / 2).min(mlc.leaf_boundaries_mm.len().saturating_sub(1));
    if pairs == 0 {
        return;
    }

    let jaw_x = cp.jaws_x_mm.unwrap_or([-extent_mm, extent_mm]);
    let jaw_y = cp.jaws_y_mm.unwrap_or([-extent_mm, extent_mm]);
    let fill = Color32::from_rgba_unmultiplied(180, 140, 0, 32);
    let stroke = Stroke::new(1.0, Color32::from_rgb(180, 140, 0));

    for leaf_idx in 0..pairs {
        let bank_b = leaf_idx + pairs;
        if bank_b >= positions.len() || leaf_idx + 1 >= mlc.leaf_boundaries_mm.len() {
            break;
        }

        let boundary0 = mlc.leaf_boundaries_mm[leaf_idx];
        let boundary1 = mlc.leaf_boundaries_mm[leaf_idx + 1];
        let pos0 = positions[leaf_idx];
        let pos1 = positions[bank_b];
        let low = pos0.min(pos1);
        let high = pos0.max(pos1);

        if mlc.device_type == "MLCY" {
            let x0 = boundary0.max(jaw_x[0]);
            let x1 = boundary1.min(jaw_x[1]);
            let y0 = low.max(jaw_y[0]);
            let y1 = high.min(jaw_y[1]);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let open_rect = Rect::from_min_max(to_screen(x0, y1), to_screen(x1, y0));
            painter.rect_filled(open_rect, 0.0, fill);
            painter.rect_stroke(open_rect, 0.0, stroke, egui::StrokeKind::Outside);
        } else {
            let x0 = low.max(jaw_x[0]);
            let x1 = high.min(jaw_x[1]);
            let y0 = boundary0.max(jaw_y[0]);
            let y1 = boundary1.min(jaw_y[1]);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let open_rect = Rect::from_min_max(to_screen(x0, y1), to_screen(x1, y0));
            painter.rect_filled(open_rect, 0.0, fill);
            painter.rect_stroke(open_rect, 0.0, stroke, egui::StrokeKind::Outside);
        }
    }
}

fn render_three_d(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _spacing: (f32, f32, f32),
    _dirty: &mut PaneDirtyFlags,
) {
    let Some(volume) = viewer.volume.as_ref().map(Arc::clone) else {
        ui.label(
            RichText::new("No image volume.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    // ── Drain any completed iso-surface build ───────────────────────────────
    let mut just_built = false;
    if let Some(rx) = viewer.three_d_state.pending.take() {
        match rx.try_recv() {
            Ok(result) => {
                if result.generation == viewer.three_d_state.generation {
                    let skin_n = result.skin.as_ref().map(|m| m.indices.len() / 3).unwrap_or(0);
                    let bone_n = result.bone.as_ref().map(|m| m.indices.len() / 3).unwrap_or(0);
                    viewer.three_d_state.skin = result.skin;
                    viewer.three_d_state.bone = result.bone;
                    viewer.three_d_state.target = result.center_mm;
                    viewer.three_d_state.radius = result.radius_mm * 2.5;
                    viewer.three_d_state.base_radius = viewer.three_d_state.radius;
                    log::info!(
                        "[3D] build delivered to UI: skin_tris={skin_n} bone_tris={bone_n} \
                         target=({:.1},{:.1},{:.1}) radius={:.1}",
                        viewer.three_d_state.target[0],
                        viewer.three_d_state.target[1],
                        viewer.three_d_state.target[2],
                        viewer.three_d_state.radius,
                    );
                    just_built = true;
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                viewer.three_d_state.pending = Some(rx);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                log::warn!("[3D] iso-build channel disconnected (build failed)");
                viewer.three_d_state.build_failed = true;
            }
        }
    }
    if just_built {
        ui.ctx().request_repaint();
    }

    // ── Kick off a build if we don't have one yet ───────────────────────────
    if !viewer.three_d_state.build_started
        && viewer.three_d_state.skin.is_none()
        && viewer.three_d_state.bone.is_none()
    {
        viewer.three_d_state.build_started = true;
        viewer.three_d_state.pending = Some(three_d::spawn_iso_build(
            volume.clone(),
            viewer.three_d_state.generation,
            viewer.iso_smoothing.blur_passes(),
            // Modality now lives on the volume itself — single source of truth.
            volume.modality.clone(),
        ));
    }

    // ── Allocate the full pane rect for the 3D viewport ─────────────────────
    let rect = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    if rect.width() < 8.0 || rect.height() < 8.0 {
        return;
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::BLACK);

    let pixels_per_point = ui.ctx().pixels_per_point();
    let viewport_size = (
        (rect.width() * pixels_per_point).round().max(1.0) as u32,
        (rect.height() * pixels_per_point).round().max(1.0) as u32,
    );

    // ── Interaction: drag = orbit, Ctrl+scroll = zoom ───────────────────────
    if response.dragged_by(egui::PointerButton::Primary) {
        let delta = ui.input(|i| i.pointer.delta());
        viewer.three_d_state.azimuth_deg += delta.x * 0.5;
        viewer.three_d_state.elevation_deg = (viewer.three_d_state.elevation_deg
            + delta.y * 0.5)
            .clamp(-85.0, 85.0);
    }
    let ctrl_scroll = ui.input(|i| {
        if !response.hovered() {
            return 0.0;
        }
        i.events.iter().fold(0.0, |acc, e| match e {
            egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.ctrl => acc + delta.y,
            _ => acc,
        })
    });
    if ctrl_scroll != 0.0 {
        let factor = (1.0 - ctrl_scroll.signum() * 0.1).clamp(0.5, 1.5);
        viewer.three_d_state.radius =
            (viewer.three_d_state.radius * factor).clamp(20.0, viewer.three_d_state.base_radius * 5.0);
        ui.ctx().request_repaint();
    }

    // ── If nothing is ready yet, draw a status hint and stop ────────────────
    let has_any_mesh = viewer.three_d_state.skin.is_some() || viewer.three_d_state.bone.is_some();
    if !has_any_mesh {
        let msg = if viewer.three_d_state.build_failed {
            "Failed to extract surfaces from the CT volume."
        } else {
            "Building 3D surfaces from the CT volume…"
        };
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            msg,
            FontId::proportional(13.0),
            TEXT_SECONDARY,
        );
        if !viewer.three_d_state.build_failed {
            ui.ctx().request_repaint();
        }
        // Border for visual consistency with the MLC pane.
        painter.rect_stroke(
            rect,
            0.0,
            Stroke::new(1.0, TAB_STROKE),
            egui::StrokeKind::Outside,
        );
        return;
    }

    // ── Sync camera target to cursor so 2D panning moves the 3D scene ──────────
    {
        let (dz, dy, dx) = volume.spacing;
        let o = volume.origin;
        viewer.three_d_state.target = [
            o[0] + viewer.cursor.x * dx,
            o[1] + viewer.cursor.y * dy,
            o[2] + viewer.cursor.z * dz,
        ];
    }

    // ── Camera matrices for this frame ──────────────────────────────────────
    let aspect = rect.width() / rect.height().max(1.0);
    let (view_proj, camera_pos) = three_d::build_view_proj(
        viewer.three_d_state.target,
        viewer.three_d_state.azimuth_deg,
        viewer.three_d_state.elevation_deg,
        viewer.three_d_state.radius,
        aspect,
    );
    // Light along the camera forward direction with a slight offset so surfaces
    // closer to the viewer are brighter.
    let light_dir = {
        let to_target = [
            viewer.three_d_state.target[0] - camera_pos[0],
            viewer.three_d_state.target[1] - camera_pos[1],
            viewer.three_d_state.target[2] - camera_pos[2],
        ];
        let len =
            (to_target[0].powi(2) + to_target[1].powi(2) + to_target[2].powi(2)).sqrt().max(1e-6);
        [to_target[0] / len, to_target[1] / len, to_target[2] / len]
    };

    // ── Snapshot meshes + structures for the upload path ────────────────────
    let structure_uploads = collect_structure_uploads(viewer);
    // Fold per-frame toggleable flags into the upload signature so a change
    // (e.g. user disabling the bone surface in settings) bumps the generation
    // and forces the GPU cache to re-upload with the new mesh selection.
    let upload_signature =
        structure_signature(&structure_uploads) ^ (viewer.show_bone_surface as u64);
    if upload_signature != viewer.three_d_state.last_structures_signature {
        viewer.three_d_state.last_structures_signature = upload_signature;
        // Pull a fresh globally-unique id so the shared GPU cache definitely
        // sees a change. A simple +=1 could end up matching a *different*
        // viewer's existing cached_generation and silently skip the re-upload.
        viewer.three_d_state.generation = three_d::fresh_generation();
    }
    let upload = three_d::MeshUpload {
        skin: viewer.three_d_state.skin.clone(),
        // Setting toggle — instant skip without invalidating the cached build.
        bone: if viewer.show_bone_surface {
            viewer.three_d_state.bone.clone()
        } else {
            None
        },
        structures: structure_uploads,
    };
    let callback = three_d::ThreeDPaintCallback {
        view_proj,
        camera_pos,
        light_dir,
        generation: viewer.three_d_state.generation,
        viewport_size,
        upload: Some(upload),
    };

    // `new_paint_callback` already returns an `egui::PaintCallback` with the
    // wgpu-renderer-recognized inner Arc — do NOT wrap it again, that hides
    // the callback from egui_wgpu and the pane silently renders nothing.
    let cb = eframe::egui_wgpu::Callback::new_paint_callback(rect, callback);
    painter.add(cb);

    // ── Patient-orientation labels + axis lines ─────────────────────────────
    // For each of the six DICOM-LPS axes we project the world-space axis
    // through the camera basis to find its 2-D screen direction, then place
    // a label at the corresponding edge of the viewport. Letters are drawn
    // upright (egui text never rotates); only their *position* rotates with
    // the camera orbit, matching the convention from the MPR views. Three
    // thin axis lines through the patient are drawn at the same time in the
    // same colour and clipped just short of the labels.
    draw_three_d_orientation_labels(&painter, rect, viewer.three_d_state.target, camera_pos);

    // ── RT Plan beam geometry overlay ────────────────────────────────────────
    if viewer.show_treatment_beams || viewer.show_setup_beams {
    if let Some(plan) = viewer.rt_plan.as_ref() {
        let hover_pos = ui.input(|i| i.pointer.hover_pos()).filter(|&p| rect.contains(p));
        if let Some((tooltip_pos, tooltip_text)) =
            draw_beam_overlays_3d(&painter, rect, view_proj, plan, hover_pos,
                                  viewer.show_treatment_beams, viewer.show_setup_beams)
        {
            let galley = painter.layout_no_wrap(
                tooltip_text,
                FontId::proportional(11.0),
                Color32::WHITE,
            );
            let tl = Pos2::new(
                (tooltip_pos.x + 14.0).min(rect.max.x - galley.size().x - 10.0),
                (tooltip_pos.y - galley.size().y - 8.0).max(rect.min.y + 4.0),
            );
            let bg = Rect::from_min_size(tl, galley.size() + Vec2::splat(6.0));
            painter.rect_filled(bg, 3.0, Color32::from_rgba_unmultiplied(20, 20, 20, 220));
            painter.rect_stroke(
                bg,
                3.0,
                Stroke::new(0.5, Color32::from_gray(90)),
                egui::StrokeKind::Outside,
            );
            painter.galley(bg.min + Vec2::splat(3.0), galley, Color32::WHITE);
        }
    }
    } // end if viewer.show_beams

    // ── Border on top of the 3D viewport ────────────────────────────────────
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, TAB_STROKE),
        egui::StrokeKind::Outside,
    );
}

/// Draws the six anatomical orientation labels (L/R/A/P/S/I) around the edge
/// of the 3D viewport plus three thin axis lines through the patient on the
/// same axes. Both labels and lines disappear together once an axis tips
/// past the hide threshold (~13° from the camera direction). Line endpoints
/// are anchored to the label positions in screen space, then shortened by
/// `LABEL_CLEARANCE` so the line never overlaps a letter.
fn draw_three_d_orientation_labels(
    painter: &egui::Painter,
    rect: Rect,
    target: [f32; 3],
    camera_pos: [f32; 3],
) {
    // Camera basis (right=s, up=u, forward=f) — matches `build_view_proj`'s
    // RH look-at construction, with world-up locked to +Z (patient superior).
    let f = {
        let v = [
            target[0] - camera_pos[0],
            target[1] - camera_pos[1],
            target[2] - camera_pos[2],
        ];
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
        [v[0] / len, v[1] / len, v[2] / len]
    };
    let up_world = [0.0_f32, 0.0, 1.0];
    let cross = |a: [f32; 3], b: [f32; 3]| -> [f32; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let normalize = |v: [f32; 3]| -> [f32; 3] {
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
        [v[0] / len, v[1] / len, v[2] / len]
    };
    let s = normalize(cross(f, up_world));   // screen-right axis (world LPS)
    let u = cross(s, f);                     // screen-up axis (already unit)
    let dot3 = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

    // DICOM LPS: +X = patient Left, +Y = Posterior, +Z = Superior.
    let axes: [(&str, [f32; 3]); 6] = [
        ("L", [ 1.0, 0.0, 0.0]),
        ("R", [-1.0, 0.0, 0.0]),
        ("P", [ 0.0, 1.0, 0.0]),
        ("A", [ 0.0,-1.0, 0.0]),
        ("S", [ 0.0, 0.0, 1.0]),
        ("I", [ 0.0, 0.0,-1.0]),
    ];

    const INSET: f32 = 14.0;
    let center = rect.center();
    let half_w = (rect.width() * 0.5 - INSET).max(0.0);
    let half_h = (rect.height() * 0.5 - INSET).max(0.0);
    let font = FontId::proportional(13.0);
    let color = Color32::from_rgb(255, 220, 0);

    // ── Edge-stick vs. move-inward thresholds ────────────────────────────
    // `len` is sin(angle-between-axis-and-camera-forward). When the axis is
    // mostly in the screen plane (len ≥ EDGE_THRESHOLD), the label sticks
    // to the corresponding viewport edge. Once the angle drops below 45°
    // (len < cos 45° ≈ 0.707), the label leaves the edge and moves toward
    // the centre, reflecting the fact that the axis is foreshortened. When
    // it gets within ~13° of the camera direction (len < HIDE_THRESHOLD)
    // it disappears entirely — at that point the four labels still on the
    // edges already convey the orientation, and a near-centre label would
    // collide with the opposite-axis label.
    const EDGE_THRESHOLD: f32 = 0.707; // 45°
    const HIDE_THRESHOLD: f32 = 0.22;  // ~13°

    // ── Thin anatomical axis lines (drawn first so labels render on top) ───
    // One line per LPS axis (X = L/R, Y = A/P, Z = S/I). Endpoints are
    // computed in *screen* space using exactly the same formula the labels
    // use, then shortened by `LABEL_CLEARANCE` so the line never overlaps
    // the letter. Each line vanishes alongside its label pair (same
    // HIDE_THRESHOLD check).
    let line_axes: [[f32; 3]; 3] = [
        [1.0, 0.0, 0.0], // X — L/R
        [0.0, 1.0, 0.0], // Y — A/P
        [0.0, 0.0, 1.0], // Z — S/I
    ];
    const LABEL_CLEARANCE: f32 = 12.0; // ≈ font ascent for 13 px text
    let axis_stroke = Stroke::new(0.75, color);
    for axis in line_axes {
        let sx = dot3(s, axis);
        let sy = -dot3(u, axis);
        let len = (sx * sx + sy * sy).sqrt();
        if len < HIDE_THRESHOLD {
            continue;
        }
        let nx = sx / len;
        let ny = sy / len;
        let tx = if nx.abs() > 1e-6 { half_w / nx.abs() } else { f32::INFINITY };
        let ty = if ny.abs() > 1e-6 { half_h / ny.abs() } else { f32::INFINITY };
        let t_edge = tx.min(ty);
        let radius_scale = (len / EDGE_THRESHOLD).min(1.0);
        let t_label = t_edge * radius_scale;
        let half_line = t_label - LABEL_CLEARANCE;
        if half_line < 4.0 {
            // Labels are too close to centre to fit a meaningful line.
            continue;
        }
        let pos = Pos2::new(center.x + nx * half_line, center.y + ny * half_line);
        let neg = Pos2::new(center.x - nx * half_line, center.y - ny * half_line);
        painter.line_segment([neg, pos], axis_stroke);
    }

    for (label, axis) in axes {
        // Screen-space direction: x = axis · right, y = -(axis · up)
        // (negate because screen y grows downward but `u` is world-up).
        let sx = dot3(s, axis);
        let sy = -dot3(u, axis);
        let len = (sx * sx + sy * sy).sqrt();
        if len < HIDE_THRESHOLD {
            continue;
        }
        let nx = sx / len;
        let ny = sy / len;
        // Distance from centre to the inset rect edge along (nx, ny).
        let tx = if nx.abs() > 1e-6 { half_w / nx.abs() } else { f32::INFINITY };
        let ty = if ny.abs() > 1e-6 { half_h / ny.abs() } else { f32::INFINITY };
        let t_edge = tx.min(ty);
        // For shallow angles (len < EDGE_THRESHOLD), shrink the radius so
        // the label drifts inward proportionally to the in-plane axis length.
        let radius_scale = (len / EDGE_THRESHOLD).min(1.0);
        let t = t_edge * radius_scale;
        let pos = Pos2::new(center.x + nx * t, center.y + ny * t);
        painter.text(pos, Align2::CENTER_CENTER, label, font.clone(), color);
    }
}

/// Projects a 3-D patient-space point through the camera matrix to viewport
/// screen coordinates. Returns `None` when the point is behind the near plane.
fn world_to_screen(pos: [f32; 3], vp: [[f32; 4]; 4], rect: Rect) -> Option<Pos2> {
    // `vp` is column-major: vp[col][row].  This matches the WGSL `M * v` convention.
    let x = vp[0][0]*pos[0] + vp[1][0]*pos[1] + vp[2][0]*pos[2] + vp[3][0];
    let y = vp[0][1]*pos[0] + vp[1][1]*pos[1] + vp[2][1]*pos[2] + vp[3][1];
    let w = vp[0][3]*pos[0] + vp[1][3]*pos[1] + vp[2][3]*pos[2] + vp[3][3];
    if w < 1e-4 { return None; }
    let ndx = x / w;
    let ndy = y / w;
    Some(Pos2::new(
        (ndx + 1.0) * 0.5 * rect.width()  + rect.min.x,
        (1.0 - ndy) * 0.5 * rect.height() + rect.min.y,
    ))
}

/// Returns a screen position even when outside the viewport rect (w > 0).
/// Used to extrapolate where an off-screen source point would land so the
/// label can be clamped to the boundary.
fn world_to_screen_unclamped(pos: [f32; 3], vp: [[f32; 4]; 4], rect: Rect) -> Option<Pos2> {
    let x = vp[0][0]*pos[0] + vp[1][0]*pos[1] + vp[2][0]*pos[2] + vp[3][0];
    let y = vp[0][1]*pos[0] + vp[1][1]*pos[1] + vp[2][1]*pos[2] + vp[3][1];
    let w = vp[0][3]*pos[0] + vp[1][3]*pos[1] + vp[2][3]*pos[2] + vp[3][3];
    if w <= 0.0 { return None; }
    Some(Pos2::new(
        (x / w + 1.0) * 0.5 * rect.width()  + rect.min.x,
        (1.0 - y / w) * 0.5 * rect.height() + rect.min.y,
    ))
}

/// Given a ray from `inside` (inside `rect`) toward `outside`, returns the
/// point where the ray exits the rect boundary.
fn line_rect_exit(inside: Pos2, outside: Pos2, rect: Rect) -> Pos2 {
    let d = outside - inside;
    let mut t = 1.0_f32;
    if d.x >  1e-4 { t = t.min((rect.max.x - inside.x) / d.x); }
    else if d.x < -1e-4 { t = t.min((rect.min.x - inside.x) / d.x); }
    if d.y >  1e-4 { t = t.min((rect.max.y - inside.y) / d.y); }
    else if d.y < -1e-4 { t = t.min((rect.min.y - inside.y) / d.y); }
    inside + d * t.clamp(0.0, 1.0)
}

/// Rodrigues' rotation: rotate `v` around unit `axis` by `angle` radians.
fn rodrigues_rotate(v: [f32; 3], axis: [f32; 3], angle: f32) -> [f32; 3] {
    let (cos_a, sin_a) = (angle.cos(), angle.sin());
    add3(add3(
        scale3(v, cos_a),
        scale3(cross3(axis, v), sin_a)),
        scale3(axis, dot3(axis, v) * (1.0 - cos_a)),
    )
}

/// Returns the signed arc in degrees that the gantry traverses from `first` to
/// `last` given a rotation direction ("CW", "CC", or anything else for short arc).
fn signed_arc_deg(first: f32, last: f32, direction: &str) -> f32 {
    let diff = last - first;
    match direction.trim().to_ascii_uppercase().as_str() {
        "CW" => if diff > 0.0 { diff } else if diff < 0.0 { diff + 360.0 } else { 0.0 },
        "CC" => if diff < 0.0 { diff } else if diff > 0.0 { diff - 360.0 } else { 0.0 },
        _ => {
            let mut d = diff;
            while d >  180.0 { d -= 360.0; }
            while d < -180.0 { d += 360.0; }
            d
        }
    }
}

/// Samples `steps+1` arc points by rotating in the plane of the two
/// source–isocenter vectors (Rodrigues), respecting CW/CC direction so that
/// arcs spanning more than 180° are drawn correctly.  `arc_diff_deg` is the
/// signed sweep produced by `signed_arc_deg`.
fn arc_source_points_directed(
    iso:           [f32; 3],
    first_gantry:  f32,
    couch:         f32,
    sad:           f32,
    arc_diff_deg:  f32,
    steps:         usize,
) -> Vec<[f32; 3]> {
    let last_gantry = first_gantry + arc_diff_deg;
    let u = scale3(bev_mod::beam_direction(first_gantry, couch), -1.0);
    let v = scale3(bev_mod::beam_direction(last_gantry,  couch), -1.0);

    let n_raw = cross3(u, v);
    let n_len = (n_raw[0]*n_raw[0] + n_raw[1]*n_raw[1] + n_raw[2]*n_raw[2]).sqrt();
    if n_len < 1e-6 {
        return vec![add3(iso, scale3(u, sad)), add3(iso, scale3(v, sad))];
    }
    let n = normalize3(n_raw);

    let short_angle = dot3(u, v).clamp(-1.0, 1.0).acos();

    // Determine whether CW (increasing gantry) maps to +n or -n rotation.
    let u_cw = scale3(bev_mod::beam_direction(first_gantry + 0.1, couch), -1.0);
    let cw_is_positive = dot3(cross3(u, u_cw), n) > 0.0;

    let is_cw    = arc_diff_deg > 0.0;
    let base_ang = if arc_diff_deg.abs() <= 180.0 { short_angle } else { std::f32::consts::TAU - short_angle };
    let theta: f32 = if is_cw == cw_is_positive { base_ang } else { -base_ang };

    (0..=steps).map(|i| {
        let t = i as f32 / steps as f32;
        add3(iso, scale3(rodrigues_rotate(u, n, theta * t), sad))
    }).collect()
}

fn draw_dashed_line(painter: &egui::Painter, a: Pos2, b: Pos2, stroke: Stroke, dash: f32, gap: f32) {
    let delta = b - a;
    let total = delta.length();
    if total < 1.0 { return; }
    let dir = delta / total;
    let period = dash + gap;
    let mut t = 0.0_f32;
    while t < total {
        let t_end = (t + dash).min(total);
        painter.line_segment([a + dir * t, a + dir * t_end], stroke);
        t += period;
    }
}

fn point_seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let ap = p - a;
    let len_sq = ab.length_sq();
    if len_sq < 1e-6 { return ap.length(); }
    let t = (ap.dot(ab) / len_sq).clamp(0.0, 1.0);
    (p - (a + ab * t)).length()
}

/// Draws RT plan beam geometry over the 3D viewport as a 2D overlay.
///
/// Static beams: one dashed blue line from X-ray source to isocenter.
/// Arc beams: dashed lines at start and end gantry angles, connected by a
/// smooth arc lying in the plane of those two lines (Rodrigues rotation).
///
/// Returns `(hover_pos, tooltip_text)` when the pointer is within 8 px of
/// any beam line so the caller can display a styled tooltip.
fn draw_beam_overlays_3d(
    painter: &egui::Painter,
    rect: Rect,
    view_proj: [[f32; 4]; 4],
    plan: &crate::model::RtPlan,
    hover_pos: Option<Pos2>,
    show_treatment: bool,
    show_setup: bool,
) -> Option<(Pos2, String)> {
    let hover_color = Color32::WHITE;
    const HOVER_DIST:  f32   = 8.0;
    const ARC_STEPS:   usize = 32;
    const DASH:        f32   = 7.0;
    const GAP:         f32   = 4.0;
    const LABEL_INSET: f32   = 18.0;

    let mut tooltip: Option<(Pos2, String)> = None;

    for beam in &plan.beams {
        let is_treatment = beam.treatment_delivery_type.eq_ignore_ascii_case("TREATMENT");
        if is_treatment && !show_treatment { continue; }
        if !is_treatment && !show_setup    { continue; }

        let sad = beam.source_axis_distance_mm.unwrap_or(1000.0);

        let Some(iso) = beam.control_points.iter().find_map(|cp| cp.isocenter_mm) else {
            continue;
        };

        let first_gantry   = beam.control_points.first().map(|cp| cp.gantry_angle_deg).unwrap_or(0.0);
        let last_gantry    = beam.control_points.last() .map(|cp| cp.gantry_angle_deg).unwrap_or(0.0);
        let couch          = beam.control_points.first().map(|cp| cp.patient_support_angle_deg).unwrap_or(0.0);
        let rotation_dir   = beam.control_points.first().map(|cp| cp.gantry_rotation_direction.as_str()).unwrap_or("");
        let is_arc = beam.control_points.len() >= 2 && (first_gantry - last_gantry).abs() > 1.0;
        let arc_diff = signed_arc_deg(first_gantry, last_gantry, rotation_dir);

        let source_at = |gantry: f32| -> [f32; 3] {
            let dir = bev_mod::beam_direction(gantry, couch);
            add3(iso, scale3(dir, -sad))
        };

        let beam_color = if is_treatment {
            Color32::from_rgb(255, 80, 80)
        } else {
            Color32::from_rgb(80, 160, 255)
        };

        let iso_screen = world_to_screen(iso, view_proj, rect);
        let src_start  = source_at(first_gantry);
        let src_end    = source_at(last_gantry);

        // ── Hover test ───────────────────────────────────────────────────────
        let mut min_dist = f32::MAX;
        if let Some(hp) = hover_pos {
            let test = |a3: [f32; 3], b3: [f32; 3]| -> f32 {
                match (world_to_screen(a3, view_proj, rect), world_to_screen(b3, view_proj, rect)) {
                    (Some(a2), Some(b2)) => point_seg_dist(hp, a2, b2),
                    _ => f32::MAX,
                }
            };
            min_dist = min_dist.min(test(src_start, iso));
            if is_arc {
                min_dist = min_dist.min(test(src_end, iso));
                let pts = arc_source_points_directed(iso, first_gantry, couch, sad, arc_diff, ARC_STEPS);
                for w in pts.windows(2) {
                    min_dist = min_dist.min(test(w[0], w[1]));
                }
            }
        }

        let is_hovered = min_dist < HOVER_DIST;
        let stroke = if is_hovered {
            Stroke::new(2.5, hover_color)
        } else {
            Stroke::new(1.5, beam_color)
        };

        // ── Draw ─────────────────────────────────────────────────────────────
        if let (Some(s), Some(i)) = (world_to_screen(src_start, view_proj, rect), iso_screen) {
            draw_dashed_line(painter, s, i, stroke, DASH, GAP);
        }
        if is_arc {
            if let (Some(s), Some(i)) = (world_to_screen(src_end, view_proj, rect), iso_screen) {
                draw_dashed_line(painter, s, i, stroke, DASH, GAP);
            }
            let pts     = arc_source_points_directed(iso, first_gantry, couch, sad, arc_diff, ARC_STEPS);
            let screens: Vec<Option<Pos2>> = pts.iter()
                .map(|&p| world_to_screen(p, view_proj, rect))
                .collect();
            for w in screens.windows(2) {
                if let (Some(a), Some(b)) = (w[0], w[1]) {
                    painter.line_segment([a, b], stroke);
                }
            }
        }

        // ── Beam name label at the source end, clamped to viewport ───────────
        let color = if is_hovered { hover_color } else { beam_color };
        if let Some(src_unc) = world_to_screen_unclamped(src_start, view_proj, rect) {
            let label_pos = if rect.shrink(LABEL_INSET).contains(src_unc) {
                // Source well inside viewport: offset slightly away from isocenter.
                let outward = if let Some(iso_s) = iso_screen {
                    let d = src_unc - iso_s;
                    let len = d.length();
                    if len > 1.0 { d / len * 8.0 } else { Vec2::new(0.0, -8.0) }
                } else {
                    Vec2::new(0.0, -8.0)
                };
                src_unc + outward
            } else if let Some(iso_s) = iso_screen {
                // Source off-screen: place label at the line's viewport-boundary
                // crossing, then nudge LABEL_INSET pixels toward the isocenter.
                let exit   = line_rect_exit(iso_s, src_unc, rect);
                let inward = {
                    let d = iso_s - exit;
                    let len = d.length();
                    if len > 1.0 { d / len * LABEL_INSET } else { Vec2::ZERO }
                };
                exit + inward
            } else {
                continue;
            };
            painter.text(label_pos, Align2::LEFT_CENTER, &beam.name, FontId::proportional(11.0), color);
        }

        // ── Tooltip ───────────────────────────────────────────────────────────
        if is_hovered && tooltip.is_none() {
            let hp = hover_pos.unwrap();
            tooltip = if is_arc {
                let dir_label = match rotation_dir.trim().to_ascii_uppercase().as_str() {
                    "CW" => " CW", "CC" => " CC", _ => "",
                };
                Some((hp, format!(
                    "{} (arc)\nGantry: {:.1}° → {:.1}° ({:+.1}°{})\nCouch: {:.1}°\nSAD: {:.0} mm",
                    beam.name, first_gantry, last_gantry, arc_diff, dir_label, couch, sad,
                )))
            } else {
                Some((hp, format!(
                    "{}\nGantry: {:.1}°\nCouch: {:.1}°\nSAD: {:.0} mm",
                    beam.name, first_gantry, couch, sad,
                )))
            };
        }
    }

    tooltip
}

fn collect_structure_uploads(viewer: &MprViewer) -> Vec<(three_d::SurfaceMesh, Color32)> {
    let Some(cache) = viewer.structure_masks.as_ref() else {
        return Vec::new();
    };
    // RT contour vertices are stored RELATIVE to the CT origin (the rtstruct
    // worker subtracts origin_mm from each contour point on import). The
    // skin/bone iso-surfaces, by contrast, are in absolute patient LPS. Shift
    // structure vertices back into absolute LPS so they share a frame with
    // skin/bone in the 3D view.
    let origin = viewer
        .volume
        .as_ref()
        .map(|v| v.origin)
        .unwrap_or([0.0, 0.0, 0.0]);
    let mut out = Vec::new();
    for (i, structure) in viewer.structures.iter().enumerate() {
        if !structure.visible {
            continue;
        }
        if let Some(Some(mesh)) = cache.per_structure.get(i) {
            out.push((three_d::structure_to_surface_with_offset(mesh, origin), structure.color));
        }
    }
    out
}

fn structure_signature(uploads: &[(three_d::SurfaceMesh, Color32)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uploads.len().hash(&mut hasher);
    for (mesh, color) in uploads {
        mesh.indices.len().hash(&mut hasher);
        mesh.vertices.len().hash(&mut hasher);
        color.to_array().hash(&mut hasher);
    }
    hasher.finish()
}