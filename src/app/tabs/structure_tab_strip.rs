//! Tab strip for the Structure View panel — its top level, drawn where the
//! browser and viewer areas draw theirs so all three lines up.
//!
//! Unlike the browser and viewer strips, the tab set here is not a `Vec` the
//! user grows: each tab *is* a `StructureViewContent` variant, and a variant is
//! present when its state exists. Query Attributes always applies to the
//! selected tree node, so it is always shown and cannot be closed; RT Bundles
//! appears once "View RT Data" has populated the tab's `rt_bundle_state`, and
//! closing it drops that state.

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align2, FontId, Pos2, Rect, Sense, Vec2};

use crate::ui::structure_view::StructureViewContent;
use crate::ui::tab_strip::{
    CLOSE_SIZE, Orientation, PAD_LEFT, PAD_RIGHT, TAB_HEIGHT, TAB_MAX_WIDTH, TAB_MIN_WIDTH,
    TEXT_CLOSE_GAP, TabPalette, draw_baseline, paint_tab_shape, tab_palette,
};

pub(in crate::app) enum StructureTabAction {
    Select(StructureViewContent),
    /// Close the RT Bundles tab: drops the bundle state and falls back to the
    /// Query Attributes tab.
    CloseRtBundles,
    /// Close the Series tab: drops the overview state, stops any thumbnail
    /// fetching and frees its textures.
    CloseSeriesOverview,
    /// Hide the whole Structure View panel (the old title tab's ✕).
    HidePanel,
}

/// Draw the strip and return the user's actions for the caller to apply once
/// the strip is done (deferred-mutation convention).
///
/// `has_rt_bundles` and `has_series_overview` decide whether those tabs exist
/// at all — each is present exactly while its state is.
pub(in crate::app) fn show_structure_tab_strip(
    ui: &mut egui::Ui,
    active: &StructureViewContent,
    has_rt_bundles: bool,
    has_series_overview: bool,
) -> Vec<StructureTabAction> {
    let mut actions = Vec::new();
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut active_rect: Option<Rect> = None;

    // Breathing room above the tabs, matching the browser and viewer strips —
    // this strip sits at the same level as theirs, so the three baselines have
    // to come out at the same y.
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        // The hide button sits at the right edge; the tabs scroll in what's
        // left. The drawer can be as narrow as 190 px, which two tabs at their
        // minimum width already exceed — scroll rather than let them spill out.
        let hide_w = CLOSE_SIZE + 8.0;
        let strip_w = (ui.available_width() - hide_w).max(0.0);
        egui::ScrollArea::horizontal()
            .id_salt("structure_tab_scroll")
            .max_width(strip_w)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    let rect = draw_one_tab(
                        ui,
                        "Attributes",
                        "DICOM attributes of the selected tree node",
                        *active == StructureViewContent::QueryAttributes,
                        false,
                        &pal,
                        &font,
                        &mut actions,
                        StructureViewContent::QueryAttributes,
                    );
                    if *active == StructureViewContent::QueryAttributes {
                        active_rect = Some(rect);
                    }
                    if has_rt_bundles {
                        let rect = draw_one_tab(
                            ui,
                            "RT Bundles",
                            "RT plans, structure sets and dose grouped into treatment bundles",
                            *active == StructureViewContent::RtBundles,
                            true,
                            &pal,
                            &font,
                            &mut actions,
                            StructureViewContent::RtBundles,
                        );
                        if *active == StructureViewContent::RtBundles {
                            active_rect = Some(rect);
                        }
                    }
                    if has_series_overview {
                        let rect = draw_one_tab(
                            ui,
                            "Series",
                            "Every series of this patient as a thumbnail, newest first",
                            *active == StructureViewContent::SeriesOverview,
                            true,
                            &pal,
                            &font,
                            &mut actions,
                            StructureViewContent::SeriesOverview,
                        );
                        if *active == StructureViewContent::SeriesOverview {
                            active_rect = Some(rect);
                        }
                    }
                });
            });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            draw_hide_button(ui, &pal, &mut actions);
        });
    });

    draw_baseline(ui, Orientation::Horizontal, active_rect, pal.border);
    actions
}

/// The trailing ✕ that hides the whole panel (re-shown via the View menu).
/// Mirrors the Viewer strip's hide button, which replaced that area's title tab
/// for the same reason.
fn draw_hide_button(ui: &mut egui::Ui, pal: &TabPalette, actions: &mut Vec<StructureTabAction>) {
    let size = Vec2::splat(CLOSE_SIZE + 4.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect.shrink(1.5), 3.0, pal.close_hover_bg);
    }
    let col = if resp.hovered() {
        pal.close_hover_fg
    } else {
        pal.close_idle
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "✕",
        FontId::proportional(11.0),
        col,
    );
    if resp.on_hover_text("Hide Structure View").clicked() {
        actions.push(StructureTabAction::HidePanel);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_one_tab(
    ui: &mut egui::Ui,
    label: &str,
    hover: &str,
    is_active: bool,
    closable: bool,
    pal: &TabPalette,
    font: &FontId,
    actions: &mut Vec<StructureTabAction>,
    content: StructureViewContent,
) -> Rect {
    // ---- size + allocate ----
    let natural = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), pal.text_active)
        .size()
        .x;
    let close_extra = if closable {
        TEXT_CLOSE_GAP + CLOSE_SIZE
    } else {
        0.0
    };
    let w = PAD_LEFT + natural + close_extra + PAD_RIGHT;
    let size = Vec2::new(w.clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH), TAB_HEIGHT);
    let (rect, body_resp) = ui.allocate_exact_size(size, Sense::click());

    // Close-button hit area. Registered after the body so it wins the click
    // where the two overlap.
    let close_rect = Rect::from_center_size(
        Pos2::new(rect.right() - PAD_RIGHT - CLOSE_SIZE / 2.0, rect.center().y),
        Vec2::splat(CLOSE_SIZE),
    );
    let close_resp = closable.then(|| {
        ui.interact(
            close_rect,
            ui.id().with(("structure_tab_close", label)),
            Sense::click(),
        )
    });

    let close_hovered = close_resp.as_ref().is_some_and(|r| r.hovered());
    let hovered = body_resp.hovered() && !close_hovered;
    paint_tab_shape(ui, rect, Orientation::Horizontal, is_active, hovered, pal);

    // Label, elided with an ellipsis when it does not fit.
    let content_left = rect.left() + PAD_LEFT;
    let text_right = if closable {
        close_rect.left() - TEXT_CLOSE_GAP
    } else {
        rect.right() - PAD_RIGHT
    };
    let text_w = (text_right - content_left).max(0.0);
    let text_color = if is_active {
        pal.text_active
    } else {
        pal.text_inactive
    };
    let mut job = LayoutJob::single_section(
        label.to_owned(),
        TextFormat::simple(font.clone(), text_color),
    );
    job.wrap = TextWrapping::truncate_at_width(text_w);
    let galley = ui.painter().layout_job(job);
    let text_pos = Pos2::new(content_left, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, text_color);

    // Close glyph.
    if let Some(close_resp) = close_resp {
        if close_resp.hovered() {
            ui.painter()
                .rect_filled(close_rect.shrink(1.5), 3.0, pal.close_hover_bg);
        }
        let close_col = if close_resp.hovered() {
            pal.close_hover_fg
        } else {
            pal.close_idle
        };
        ui.painter().text(
            close_rect.center(),
            Align2::CENTER_CENTER,
            "✕",
            FontId::proportional(11.0),
            close_col,
        );
        let (hover, action) = match content {
            StructureViewContent::SeriesOverview => (
                "Close and discard the series overview",
                StructureTabAction::CloseSeriesOverview,
            ),
            _ => (
                "Close and discard the RT bundles",
                StructureTabAction::CloseRtBundles,
            ),
        };
        if close_resp.on_hover_text(hover).clicked() {
            actions.push(action);
        }
    }

    if body_resp.on_hover_text(hover).clicked() {
        actions.push(StructureTabAction::Select(content));
    }

    rect
}
