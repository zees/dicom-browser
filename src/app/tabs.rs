use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rangef, Rect, RichText, Sense, Stroke, StrokeKind,
    Vec2,
};

use crate::config::TabBarPosition;
use crate::ui::extract_data_tab::ExtractionRequest;
use crate::ui::mpr_viewer::LoadedInstanceRef;

use super::types::{SpecializedViewAction, TabContent, ViewerTab};

pub(super) enum TabAction {
    ViewRegistration(usize),
    ViewStructuredReport(usize),
    SetDiffBase(usize),
    CompareWithDiffBase(usize),
    CompareWithOpenTab {
        current_idx: usize,
        other_idx: usize,
    },
    OpenTransMove(usize),
    StartExtraction {
        tab_idx: usize,
        request: ExtractionRequest,
    },
    /// Open an attribute-viewer tab for an instance identified by its UIDs.
    /// Emitted when the user clicks "View" in the MPR sidebar's Loaded Instances section.
    OpenInstanceByUid(LoadedInstanceRef),
    ViewMlcLeaves(usize),
    ViewDoseReferences(usize),
}

// ---------------------------------------------------------------------------
// Tab-bar geometry / appearance
// ---------------------------------------------------------------------------

const TAB_HEIGHT: f32 = 26.0;
const TAB_RADIUS: u8 = 6;
/// Horizontal (top) layout only: clamp per-tab width so long labels elide
/// rather than pushing everything off-screen.
const TAB_MAX_WIDTH: f32 = 220.0;
const TAB_MIN_WIDTH: f32 = 96.0;
const PAD_LEFT: f32 = 9.0;
const PAD_RIGHT: f32 = 7.0;
const CLOSE_SIZE: f32 = 16.0;
const TEXT_CLOSE_GAP: f32 = 5.0;

#[derive(Clone, Copy, PartialEq)]
enum Orientation {
    /// Tabs stacked vertically along the left edge; content is to the right.
    Vertical,
    /// Tabs laid out horizontally across the top; content is below.
    Horizontal,
}

pub(super) fn show_instance_tabs(
    tabs: &mut Vec<ViewerTab>,
    active_tab: &mut usize,
    position: TabBarPosition,
    ui: &mut egui::Ui,
) -> Vec<TabAction> {
    let mut actions = Vec::new();
    if tabs.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Double-click an instance in the tree to view it here.")
                    .italics()
                    .color(Color32::GRAY),
            );
        });
        return actions;
    }

    let mut close_idx: Option<usize> = None;
    let mut clicked_tab: Option<usize> = None;
    let diff_targets = collect_diff_targets(tabs);

    match position {
        TabBarPosition::Left => {
            egui::Panel::left("instance_tab_bar")
                .resizable(true)
                .default_size(170.0)
                .min_size(96.0)
                .show_separator_line(false)
                .frame(strip_frame(ui))
                .show(ui, |ui| {
                    // Without this the frame's outer_rect (which egui uses to persist the panel
                    // width in PanelState) would shrink to the tab-label content width, causing
                    // the panel to snap back on every mouse-release after a resize.
                    ui.set_min_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("instance_tab_scroll")
                        .show(ui, |ui| {
                            draw_tab_strip(
                                ui,
                                Orientation::Vertical,
                                tabs,
                                *active_tab,
                                &diff_targets,
                                &mut actions,
                                &mut close_idx,
                                &mut clicked_tab,
                            );
                        });
                });
        }
        TabBarPosition::Top => {
            egui::Panel::top("instance_tab_bar_top")
                .resizable(false)
                .show_separator_line(false)
                .frame(strip_frame(ui))
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt("instance_tab_scroll_h")
                        .show(ui, |ui| {
                            draw_tab_strip(
                                ui,
                                Orientation::Horizontal,
                                tabs,
                                *active_tab,
                                &diff_targets,
                                &mut actions,
                                &mut close_idx,
                                &mut clicked_tab,
                            );
                        });
                });
        }
    }

    egui::CentralPanel::default().show(ui, |ui| {
        if let Some(idx) = close_idx {
            tabs.remove(idx);
            if !tabs.is_empty() && *active_tab >= tabs.len() {
                *active_tab = tabs.len() - 1;
            }
        }
        if let Some(i) = clicked_tab {
            *active_tab = i;
        }
        show_active_tab_content(tabs, *active_tab, ui, &mut actions);
    });

    actions
}

/// Render the currently-active tab's content into the central view area.
fn show_active_tab_content(
    tabs: &mut [ViewerTab],
    active: usize,
    ui: &mut egui::Ui,
    actions: &mut Vec<TabAction>,
) {
    if let Some(tab) = tabs.get_mut(active) {
        match &mut tab.content {
            TabContent::Attribute { loading: true, .. } => {
                show_loading_spinner(ui, "Fetching instance...");
            }
            TabContent::Attribute { viewer, .. } => {
                viewer.show_inline(ui);
            }
            TabContent::Mpr {
                loading,
                viewer,
                total_frames,
                retrieved_instances,
                total_instances,
                ..
            } => {
                let loaded = viewer.frame_count();
                let frame_total = *total_frames;
                let retrieve_total = *total_instances;
                let retrieved = *retrieved_instances;
                let has_retrieve_progress = *loading && retrieve_total > 0;
                let has_decode_progress = *loading && frame_total > 0;

                // Show the full-screen retrieve/decode spinner only while
                // frames are still streaming in (loaded == 0 and not yet
                // building the volume).  Once building starts the viewer
                // manages its own partial layout with per-pane spinners.
                if *loading && loaded == 0 && !viewer.is_building() {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            if has_retrieve_progress {
                                let progress = retrieved as f32 / retrieve_total as f32;
                                ui.add(
                                    egui::ProgressBar::new(progress)
                                        .text(format!(
                                            "Retrieving: {retrieved} / {retrieve_total} instances"
                                        ))
                                        .animate(true),
                                );
                                ui.add_space(6.0);
                            }
                            if has_decode_progress {
                                let progress = loaded as f32 / frame_total as f32;
                                ui.add(
                                    egui::ProgressBar::new(progress)
                                        .text(format!(
                                            "Decoding: {loaded} / {frame_total} frames"
                                        ))
                                        .animate(true),
                                );
                            }
                            if !has_retrieve_progress && !has_decode_progress {
                                ui.add(egui::Spinner::new().size(32.0));
                            }
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new("Retrieving and decoding series...")
                                    .italics()
                                    .color(egui::Color32::GRAY),
                            );
                        });
                    });
                    ui.ctx().request_repaint();
                } else {
                    if *loading && !viewer.is_building() {
                        if has_retrieve_progress {
                            let progress = retrieved as f32 / retrieve_total as f32;
                            ui.add(
                                egui::ProgressBar::new(progress)
                                    .text(format!(
                                        "Retrieving: {retrieved} / {retrieve_total} instances"
                                    ))
                                    .animate(true),
                            );
                        }
                        if has_decode_progress {
                            let progress = loaded as f32 / frame_total as f32;
                            ui.add(
                                egui::ProgressBar::new(progress)
                                    .text(format!("Decoding: {loaded} / {frame_total} frames"))
                                    .animate(true),
                            );
                        }
                        ui.ctx().request_repaint();
                    }
                    viewer.show(ui);
                    if let Some(inst) = viewer.pending_open_instance.take() {
                        actions.push(TabAction::OpenInstanceByUid(inst));
                    }
                }
            }
            TabContent::StructuredReport { loading: true, .. } => {
                show_loading_spinner(ui, "Fetching SR instance...");
            }
            TabContent::StructuredReport { viewer, .. } => {
                viewer.show(ui);
            }
            TabContent::Diff {
                loading,
                viewer,
                error,
                ..
            } => {
                if *loading {
                    show_loading_spinner(ui, "Fetching files for DICOM diff...");
                    ui.ctx().request_repaint();
                } else if let Some(err) = error {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(err.as_str())
                                .color(Color32::from_rgb(200, 80, 80))
                                .italics(),
                        );
                    });
                } else if let Some(viewer) = viewer {
                    viewer.show(ui);
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("No diff data available")
                                .italics()
                                .color(Color32::GRAY),
                        );
                    });
                }
            }
            TabContent::ExtractData { viewer } => {
                if let Some(request) = viewer.show_inline(ui) {
                    actions.push(TabAction::StartExtraction {
                        tab_idx: active,
                        request,
                    });
                }
            }
            TabContent::CreateZip { viewer } => {
                viewer.show_inline(ui);
            }
            TabContent::DoseReference { loading: true, .. } => {
                show_loading_spinner(ui, "Loading dose references...");
            }
            TabContent::DoseReference { viewer, .. } => {
                viewer.show(ui);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tab-strip rendering
// ---------------------------------------------------------------------------

/// Frame for the tab-bar panel. The background matches the view so the strip
/// blends edge-to-edge with the surrounding panel (no contrasting "shelf" patch
/// that would leave a darker gutter where the parent panel's padding shows
/// through); tabs read as tabs via their border and the baseline line instead.
fn strip_frame(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::new()
        .fill(ui.visuals().panel_fill)
        .inner_margin(egui::Margin {
            left: 4,
            right: 0,
            top: 4,
            bottom: 0,
        })
}

struct TabPalette {
    active_fill: Color32,
    inactive_fill: Color32,
    hover_fill: Color32,
    border: Color32,
    text_active: Color32,
    text_inactive: Color32,
    close_idle: Color32,
    close_hover_bg: Color32,
    close_hover_fg: Color32,
}

fn tab_palette(ui: &egui::Ui) -> TabPalette {
    let v = ui.visuals();
    let dark = v.dark_mode;
    TabPalette {
        // Active tab matches the view background so it reads as "attached".
        active_fill: v.panel_fill,
        // Inactive tabs contrast away from the view (lighter in dark mode,
        // darker in light mode) so they clearly sit behind the active one.
        inactive_fill: if dark {
            Color32::from_gray(46)
        } else {
            Color32::from_gray(223)
        },
        hover_fill: if dark {
            Color32::from_gray(58)
        } else {
            Color32::from_gray(212)
        },
        border: if dark {
            Color32::from_gray(72)
        } else {
            Color32::from_gray(174)
        },
        text_active: v.strong_text_color(),
        text_inactive: v.weak_text_color(),
        close_idle: v.weak_text_color(),
        close_hover_bg: if dark {
            Color32::from_gray(90)
        } else {
            Color32::from_gray(198)
        },
        close_hover_fg: Color32::from_rgb(230, 90, 90),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tab_strip(
    ui: &mut egui::Ui,
    orientation: Orientation,
    tabs: &[ViewerTab],
    active_tab: usize,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    clicked_tab: &mut Option<usize>,
) {
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut active_rect: Option<Rect> = None;

    match orientation {
        Orientation::Horizontal => {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for (i, tab) in tabs.iter().enumerate() {
                    let rect = draw_one_tab(
                        ui,
                        orientation,
                        i,
                        tab,
                        active_tab == i,
                        &pal,
                        &font,
                        diff_targets,
                        actions,
                        close_idx,
                        clicked_tab,
                    );
                    if active_tab == i {
                        active_rect = Some(rect);
                    }
                }
            });
        }
        Orientation::Vertical => {
            ui.spacing_mut().item_spacing.y = 3.0;
            for (i, tab) in tabs.iter().enumerate() {
                let rect = draw_one_tab(
                    ui,
                    orientation,
                    i,
                    tab,
                    active_tab == i,
                    &pal,
                    &font,
                    diff_targets,
                    actions,
                    close_idx,
                    clicked_tab,
                );
                if active_tab == i {
                    active_rect = Some(rect);
                }
            }
        }
    }

    // The line along the content-facing edge, broken where the active tab
    // merges into the view — the main cue that these are attached tabs.
    draw_baseline(ui, orientation, active_rect, pal.border);
}

#[allow(clippy::too_many_arguments)]
fn draw_one_tab(
    ui: &mut egui::Ui,
    orientation: Orientation,
    i: usize,
    tab: &ViewerTab,
    is_active: bool,
    pal: &TabPalette,
    font: &FontId,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    clicked_tab: &mut Option<usize>,
) -> Rect {
    let loading = tab_is_loading(tab);

    // ---- size + allocate ----
    let size = match orientation {
        Orientation::Vertical => Vec2::new(ui.available_width(), TAB_HEIGHT),
        Orientation::Horizontal => {
            let natural = ui
                .painter()
                .layout_no_wrap(tab.label.clone(), font.clone(), pal.text_active)
                .size()
                .x;
            let leading = if loading { CLOSE_SIZE } else { 0.0 };
            let w = PAD_LEFT + leading + natural + TEXT_CLOSE_GAP + CLOSE_SIZE + PAD_RIGHT;
            Vec2::new(w.clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH), TAB_HEIGHT)
        }
    };
    let (rect, body_resp) = ui.allocate_exact_size(size, Sense::click());

    // Close-button hit area. Registered after the body so it wins the click
    // where the two overlap.
    let close_rect = Rect::from_center_size(
        Pos2::new(rect.right() - PAD_RIGHT - CLOSE_SIZE / 2.0, rect.center().y),
        Vec2::splat(CLOSE_SIZE),
    );
    let close_resp = ui.interact(
        close_rect,
        ui.id().with("tab_close").with(i),
        Sense::click(),
    );

    let hovered = body_resp.hovered() && !close_resp.hovered();
    paint_tab_shape(ui, rect, orientation, is_active, hovered, pal);

    // Leading spinner for tabs whose content is still loading.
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
    let text_right = close_rect.left() - TEXT_CLOSE_GAP;
    let text_w = (text_right - content_left).max(0.0);
    let text_color = if is_active {
        pal.text_active
    } else {
        pal.text_inactive
    };
    let mut job =
        LayoutJob::single_section(tab.label.clone(), TextFormat::simple(font.clone(), text_color));
    job.wrap = TextWrapping::truncate_at_width(text_w);
    let galley = ui.painter().layout_job(job);
    let text_pos = Pos2::new(content_left, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, text_color);

    // Close glyph.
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
    let close_resp = close_resp.on_hover_text("Close tab");

    let body_resp = if loading {
        body_resp
    } else {
        body_resp.on_hover_text(tab_hover_text(tab))
    };

    if close_resp.clicked() {
        *close_idx = Some(i);
    } else if body_resp.clicked() && !loading {
        *clicked_tab = Some(i);
    }

    // The old "..." menu actions now live on the tab's right-click menu.
    tab_context_menu(&body_resp, i, tab, diff_targets, actions, close_idx);

    rect
}

fn paint_tab_shape(
    ui: &egui::Ui,
    rect: Rect,
    orientation: Orientation,
    is_active: bool,
    hovered: bool,
    pal: &TabPalette,
) {
    let painter = ui.painter();
    // Round the outer corners; keep the content-facing edge square.
    let cr = match orientation {
        Orientation::Vertical => CornerRadius {
            nw: TAB_RADIUS,
            sw: TAB_RADIUS,
            ne: 0,
            se: 0,
        },
        Orientation::Horizontal => CornerRadius {
            nw: TAB_RADIUS,
            ne: TAB_RADIUS,
            sw: 0,
            se: 0,
        },
    };
    let fill = if is_active {
        pal.active_fill
    } else if hovered {
        pal.hover_fill
    } else {
        pal.inactive_fill
    };
    painter.rect(rect, cr, fill, Stroke::new(1.0, pal.border), StrokeKind::Inside);

    if is_active {
        // Erase the border on the content-facing edge so the active tab
        // merges into the view it belongs to.
        let e = 1.5;
        let erase = match orientation {
            Orientation::Vertical => Rect::from_min_max(
                Pos2::new(rect.right() - e, rect.top()),
                Pos2::new(rect.right() + e, rect.bottom()),
            ),
            Orientation::Horizontal => Rect::from_min_max(
                Pos2::new(rect.left(), rect.bottom() - e),
                Pos2::new(rect.right(), rect.bottom() + e),
            ),
        };
        painter.rect_filled(erase, 0.0, pal.active_fill);
    }
}

// ---------------------------------------------------------------------------
// Per-area title tab
// ---------------------------------------------------------------------------

/// Draws a tab-styled title header attached to the top of one of the three
/// main areas (Browser / Structure View / Viewer). It reuses the viewer tab's
/// shape: a bordered, rounded-top tab that merges into the content below it via
/// the baseline line, so the area reads as titled by an attached tab. There is
/// no contrasting "shelf" behind it — a title tab is always the active tab, so
/// its fill already matches the panel background. The ✕ hides the area (re-shown
/// via the View menu). Returns `true` when the ✕ is clicked.
pub(super) fn area_title_tab(ui: &mut egui::Ui, label: &str) -> bool {
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut close_clicked = false;

    // A little breathing room above the tab.
    ui.add_space(4.0);

    let natural = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), pal.text_active)
        .size()
        .x;
    let w = PAD_LEFT + natural + TEXT_CLOSE_GAP + CLOSE_SIZE + PAD_RIGHT;
    let size = Vec2::new(w.clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH), TAB_HEIGHT);
    let (rect, _body) = ui.allocate_exact_size(size, Sense::hover());

    // Close-button hit area, registered so it wins clicks over the body.
    let close_rect = Rect::from_center_size(
        Pos2::new(rect.right() - PAD_RIGHT - CLOSE_SIZE / 2.0, rect.center().y),
        Vec2::splat(CLOSE_SIZE),
    );
    let close_resp = ui.interact(
        close_rect,
        ui.id().with(("area_close", label)),
        Sense::click(),
    );

    // Always the "active" (attached) tab — its area is, by definition, shown.
    paint_tab_shape(ui, rect, Orientation::Horizontal, true, false, &pal);

    // Label, elided if it does not fit.
    let content_left = rect.left() + PAD_LEFT;
    let text_right = close_rect.left() - TEXT_CLOSE_GAP;
    let text_w = (text_right - content_left).max(0.0);
    let mut job = LayoutJob::single_section(
        label.to_owned(),
        TextFormat::simple(font.clone(), pal.text_active),
    );
    job.wrap = TextWrapping::truncate_at_width(text_w);
    let galley = ui.painter().layout_job(job);
    let text_pos = Pos2::new(content_left, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, pal.text_active);

    // Close glyph.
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
    if close_resp.on_hover_text(format!("Hide {label}")).clicked() {
        close_clicked = true;
    }

    // Border line across the content-facing edge, broken under the tab.
    draw_baseline(ui, Orientation::Horizontal, Some(rect), pal.border);

    close_clicked
}

/// Draw the line at the content-facing edge of the strip, skipping the span
/// occupied by the active tab (which merges into the content instead).
fn draw_baseline(
    ui: &egui::Ui,
    orientation: Orientation,
    active_rect: Option<Rect>,
    color: Color32,
) {
    let clip = ui.clip_rect();
    let stroke = Stroke::new(1.0, color);
    let painter = ui.painter();
    match orientation {
        Orientation::Horizontal => {
            let y = active_rect.map_or(clip.bottom(), |r| r.bottom());
            let (l, r) = (clip.left(), clip.right());
            match active_rect {
                Some(a) => {
                    if a.left() > l {
                        painter.hline(Rangef::new(l, a.left().min(r)), y, stroke);
                    }
                    if a.right() < r {
                        painter.hline(Rangef::new(a.right().max(l), r), y, stroke);
                    }
                }
                None => {
                    painter.hline(Rangef::new(l, r), y, stroke);
                }
            }
        }
        Orientation::Vertical => {
            let x = active_rect.map_or(clip.right(), |r| r.right());
            let (t, b) = (clip.top(), clip.bottom());
            match active_rect {
                Some(a) => {
                    if a.top() > t {
                        painter.vline(x, Rangef::new(t, a.top().min(b)), stroke);
                    }
                    if a.bottom() < b {
                        painter.vline(x, Rangef::new(a.bottom().max(t), b), stroke);
                    }
                }
                None => {
                    painter.vline(x, Rangef::new(t, b), stroke);
                }
            }
        }
    }
}

/// Right-click menu for a tab: the specialized/diff/trans-move actions that
/// used to sit behind the inline "..." button, plus a Close entry.
fn tab_context_menu(
    resp: &egui::Response,
    i: usize,
    tab: &ViewerTab,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
) {
    let has_menu = tab_has_instance_menu(tab) && !tab_is_loading(tab);
    resp.context_menu(|ui| {
        if has_menu {
            if let Some(action) = tab_specialized_action(tab) {
                match action {
                    SpecializedViewAction::Registration => {
                        if ui.button("View Registration").clicked() {
                            actions.push(TabAction::ViewRegistration(i));
                            ui.close();
                        }
                    }
                    SpecializedViewAction::StructuredReport => {
                        if ui.button("View Structured Report").clicked() {
                            actions.push(TabAction::ViewStructuredReport(i));
                            ui.close();
                        }
                    }
                    SpecializedViewAction::RtPlan => {
                        if ui.button("View MLC Leaves").clicked() {
                            actions.push(TabAction::ViewMlcLeaves(i));
                            ui.close();
                        }
                        if ui.button("View Dose References").clicked() {
                            actions.push(TabAction::ViewDoseReferences(i));
                            ui.close();
                        }
                    }
                }
                ui.separator();
            }
            if ui.button("Set as Diff File A").clicked() {
                actions.push(TabAction::SetDiffBase(i));
                ui.close();
            }
            if ui.button("Compare with Diff File A").clicked() {
                actions.push(TabAction::CompareWithDiffBase(i));
                ui.close();
            }
            if diff_targets.iter().any(|(idx, _)| *idx != i) {
                ui.menu_button("Diff against open file", |ui| {
                    for (other_idx, other_label) in diff_targets {
                        if *other_idx == i {
                            continue;
                        }
                        if ui.button(other_label).clicked() {
                            actions.push(TabAction::CompareWithOpenTab {
                                current_idx: i,
                                other_idx: *other_idx,
                            });
                            ui.close();
                        }
                    }
                });
            } else {
                ui.add_enabled(false, egui::Button::new("Diff against open file"));
            }
            ui.separator();
            if ui.button("Trans-Move").clicked() {
                actions.push(TabAction::OpenTransMove(i));
                ui.close();
            }
            ui.separator();
        }
        if ui.button("Close tab").clicked() {
            *close_idx = Some(i);
            ui.close();
        }
    });
}

fn tab_is_loading(tab: &ViewerTab) -> bool {
    match &tab.content {
        TabContent::Attribute { loading, .. } => *loading,
        TabContent::Mpr { loading, .. } => *loading,
        TabContent::Diff { loading, .. } => *loading,
        TabContent::StructuredReport { loading, .. } => *loading,
        TabContent::ExtractData { .. } => false,
        TabContent::CreateZip { .. } => false,
        TabContent::DoseReference { loading, .. } => *loading,
    }
}

fn tab_hover_text(tab: &ViewerTab) -> String {
    match &tab.content {
        TabContent::Attribute { path, .. } => path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        TabContent::Mpr { series_uid, .. } => series_uid.clone(),
        TabContent::Diff {
            left_sop_uid,
            right_sop_uid,
            ..
        } => format!("{} vs {}", left_sop_uid, right_sop_uid),
        TabContent::StructuredReport { sop_uid, .. } => sop_uid.clone(),
        TabContent::ExtractData { viewer } => viewer.context_label.clone(),
        TabContent::CreateZip { viewer } => viewer.context_label.clone(),
        TabContent::DoseReference { sop_uid, .. } => sop_uid.clone(),
    }
}

fn tab_has_instance_menu(tab: &ViewerTab) -> bool {
    matches!(tab.content, TabContent::Attribute { .. } | TabContent::StructuredReport { .. })
}

fn tab_specialized_action(tab: &ViewerTab) -> Option<SpecializedViewAction> {
    match &tab.content {
        TabContent::Attribute {
            specialized_view,
            loading,
            ..
        } if !*loading => *specialized_view,
        _ => None,
    }
}

fn collect_diff_targets(tabs: &[ViewerTab]) -> Vec<(usize, String)> {
    tabs.iter()
        .enumerate()
        .filter_map(|(idx, tab)| match &tab.content {
            TabContent::Attribute { loading, path, .. } if !*loading => {
                let detail = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                let label = if detail.is_empty() {
                    tab.label.clone()
                } else {
                    format!("{}: {}", tab.label, detail)
                };
                Some((idx, label))
            }
            TabContent::StructuredReport { loading, sop_uid, .. } if !*loading => {
                Some((idx, format!("{}: {}", tab.label, sop_uid)))
            }
            _ => None,
        })
        .collect()
}

pub(super) fn show_loading_spinner(ui: &mut egui::Ui, msg: &str) {
    ui.centered_and_justified(|ui| {
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(32.0));
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(msg)
                    .italics()
                    .color(egui::Color32::GRAY),
            );
        });
    });
}
