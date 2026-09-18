//! Tab strip for the Structure View panel — its top level, drawn where the
//! browser and viewer areas draw theirs so all three line up.
//!
//! Now guards a single, permanent, non-closable tab: RT Bundles and Series
//! Overview moved to the Viewer as the combined `PatientOverview` tab
//! (plan-39). The strip stays — this remains the extension point for a future
//! Structure View content type — but only ever shows "Attributes".

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align2, FontId, Pos2, Rect, Sense, Vec2};

use crate::ui::tab_strip::{
    CLOSE_SIZE, Orientation, PAD_LEFT, PAD_RIGHT, TAB_HEIGHT, TAB_MAX_WIDTH, TAB_MIN_WIDTH,
    TabPalette, draw_baseline, paint_tab_shape, tab_palette,
};

pub(in crate::app) enum StructureTabAction {
    /// Hide the whole Structure View panel (the old title tab's ✕).
    HidePanel,
}

/// Draw the strip and return the user's actions for the caller to apply once
/// the strip is done (deferred-mutation convention).
pub(in crate::app) fn show_structure_tab_strip(ui: &mut egui::Ui) -> Vec<StructureTabAction> {
    let mut actions = Vec::new();
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut active_rect: Option<Rect> = None;

    // Breathing room above the tabs, matching the browser and viewer strips —
    // this strip sits at the same level as theirs, so the three baselines have
    // to come out at the same y.
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let hide_w = CLOSE_SIZE + 8.0;
        let strip_w = (ui.available_width() - hide_w).max(0.0);
        egui::ScrollArea::horizontal()
            .id_salt("structure_tab_scroll")
            .max_width(strip_w)
            .show(ui, |ui| {
                let rect = draw_one_tab(
                    ui,
                    "Attributes",
                    "DICOM attributes of the selected tree node",
                    &pal,
                    &font,
                );
                active_rect = Some(rect);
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

/// Draw the single, permanent, non-closable "Attributes" tab.
fn draw_one_tab(
    ui: &mut egui::Ui,
    label: &str,
    hover: &str,
    pal: &TabPalette,
    font: &FontId,
) -> Rect {
    let natural = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), pal.text_active)
        .size()
        .x;
    let w = PAD_LEFT + natural + PAD_RIGHT;
    let size = Vec2::new(w.clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH), TAB_HEIGHT);
    let (rect, body_resp) = ui.allocate_exact_size(size, Sense::click());

    paint_tab_shape(
        ui,
        rect,
        Orientation::Horizontal,
        true,
        body_resp.hovered(),
        pal,
    );

    let content_left = rect.left() + PAD_LEFT;
    let text_w = (rect.right() - PAD_RIGHT - content_left).max(0.0);
    let mut job = LayoutJob::single_section(
        label.to_owned(),
        TextFormat::simple(font.clone(), pal.text_active),
    );
    job.wrap = TextWrapping::truncate_at_width(text_w);
    let galley = ui.painter().layout_job(job);
    let text_pos = Pos2::new(content_left, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, pal.text_active);

    body_resp.on_hover_text(hover);
    rect
}
