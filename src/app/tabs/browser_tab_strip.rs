use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align2, FontId, Pos2, Rect, Sense, Vec2};

use crate::app::browser_tab::BrowserTab;
use crate::config::{PaneSide, SplitOrientation};
use crate::ui::tab_strip::{
    CLOSE_SIZE, Orientation, PAD_LEFT, PAD_RIGHT, TAB_HEIGHT, TAB_MAX_WIDTH, TAB_MIN_WIDTH,
    TEXT_CLOSE_GAP, TabPalette, draw_baseline, paint_tab_shape, tab_palette,
};

pub(in crate::app) enum BrowserTabAction {
    Select(usize),
    Close(usize),
    NewTab,
    /// Move the tab to the other pane of the split Tree View (plan-81),
    /// opening the split if it is closed.
    MoveToOtherPane(usize),
}

/// Tab strip for one pane of the browser panel: one tab per open backend
/// connection in `pane`, plus a trailing `[+]` mini-tab that opens a new
/// (blank) browser tab. A pane's last tab cannot be closed, nor moved away.
/// Indices in the returned actions are global (into `tabs`). Actions are
/// returned for the caller to apply after the strip has been drawn
/// (deferred-mutation convention).
pub(in crate::app) fn show_browser_tab_strip(
    ui: &mut egui::Ui,
    tabs: &[BrowserTab],
    active: usize,
    pane: PaneSide,
    split: bool,
    orientation: SplitOrientation,
) -> Vec<BrowserTabAction> {
    let mut actions = Vec::new();
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut active_rect: Option<Rect> = None;
    let in_pane = tabs.iter().filter(|t| t.pane == pane).count();
    let flags = TabFlags {
        closable: in_pane > 1,
        movable: in_pane > 1,
        split,
        orientation,
    };

    ui.add_space(4.0);
    egui::ScrollArea::horizontal()
        .id_salt(("browser_tab_scroll", pane))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for (i, tab) in tabs.iter().enumerate().filter(|(_, t)| t.pane == pane) {
                    let rect = draw_one_browser_tab(
                        ui,
                        i,
                        tab,
                        i == active,
                        flags,
                        &pal,
                        &font,
                        &mut actions,
                    );
                    if i == active {
                        active_rect = Some(rect);
                    }
                }
                draw_new_tab_button(ui, &pal, &mut actions);
            });
        });

    // The line along the content-facing edge, broken where the active tab
    // merges into the view.
    draw_baseline(ui, Orientation::Horizontal, active_rect, pal.border);
    actions
}

/// What a tab's controls allow, the same for every tab of one strip.
#[derive(Clone, Copy)]
struct TabFlags {
    closable: bool,
    movable: bool,
    split: bool,
    /// Names the panes: left/right side by side, top/bottom stacked.
    orientation: SplitOrientation,
}

#[allow(clippy::too_many_arguments)]
fn draw_one_browser_tab(
    ui: &mut egui::Ui,
    i: usize,
    tab: &BrowserTab,
    is_active: bool,
    flags: TabFlags,
    pal: &TabPalette,
    font: &FontId,
    actions: &mut Vec<BrowserTabAction>,
) -> Rect {
    let closable = flags.closable;
    let loading = tab.is_loading();
    // TLS indicator: 🔒/🔓 next to the connection name; nothing for backends
    // where TLS does not apply (filesystem) or a not-yet-connected blank tab.
    let label = match tab.connection.as_ref().and_then(|c| c.tls_enabled()) {
        Some(true) => format!("🔒 {}", tab.label()),
        Some(false) => format!("🔓 {}", tab.label()),
        None => tab.label(),
    };

    // ---- size + allocate ----
    let natural = ui
        .painter()
        .layout_no_wrap(label.clone(), font.clone(), pal.text_active)
        .size()
        .x;
    let leading = if loading { CLOSE_SIZE } else { 0.0 };
    let close_extra = if closable {
        TEXT_CLOSE_GAP + CLOSE_SIZE
    } else {
        0.0
    };
    let w = PAD_LEFT + leading + natural + close_extra + PAD_RIGHT;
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
            ui.scope_id().with("browser_tab_close").with(tab.id),
            Sense::click(),
        )
    });

    let close_hovered = close_resp.as_ref().is_some_and(|r| r.hovered());
    let hovered = body_resp.hovered() && !close_hovered;
    paint_tab_shape(ui, rect, Orientation::Horizontal, is_active, hovered, pal);

    // Leading spinner while this tab's query is in flight.
    let mut content_left = rect.left() + PAD_LEFT;
    if loading {
        let spin_rect = Rect::from_min_size(
            Pos2::new(content_left, rect.center().y - CLOSE_SIZE / 2.0),
            Vec2::splat(CLOSE_SIZE),
        );
        egui::Spinner::new().size(13.0).paint_at(ui, spin_rect);
        content_left += CLOSE_SIZE;
    }

    // Label, elided with an ellipsis when it does not fit.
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
    let mut job = LayoutJob::single_section(label, TextFormat::simple(font.clone(), text_color));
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
        if close_resp.on_hover_text("Close tab").clicked() {
            actions.push(BrowserTabAction::Close(i));
        }
    }

    // Hover tooltip: "<Backend type>: <Address>".
    let body_resp = body_resp.on_hover_text(tab.hover_text());
    if body_resp.clicked() {
        actions.push(BrowserTabAction::Select(i));
    }
    body_resp.context_menu(|ui| {
        let target = tab.pane.other().name(flags.orientation);
        let other = if flags.split {
            format!("Move to {target} pane")
        } else {
            format!("Move to {target} pane (split view)")
        };
        if ui
            .add_enabled(flags.movable, egui::Button::new(other))
            .on_disabled_hover_text("The last tab of a pane stays in it")
            .clicked()
        {
            actions.push(BrowserTabAction::MoveToOtherPane(i));
            ui.close();
        }
        if ui
            .add_enabled(closable, egui::Button::new("Close tab"))
            .clicked()
        {
            actions.push(BrowserTabAction::Close(i));
            ui.close();
        }
    });

    rect
}

/// The trailing `[+]` mini-tab that opens a new browser tab.
fn draw_new_tab_button(ui: &mut egui::Ui, pal: &TabPalette, actions: &mut Vec<BrowserTabAction>) {
    let size = Vec2::new(TAB_HEIGHT + 2.0, TAB_HEIGHT);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    paint_tab_shape(
        ui,
        rect,
        Orientation::Horizontal,
        false,
        resp.hovered(),
        pal,
    );
    let col = if resp.hovered() {
        pal.text_active
    } else {
        pal.text_inactive
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "+",
        FontId::proportional(16.0),
        col,
    );
    if resp.on_hover_text("New browser tab").clicked() {
        actions.push(BrowserTabAction::NewTab);
    }
}
