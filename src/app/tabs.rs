use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Vec2};

use crate::config::TabBarPosition;
use crate::model::extract_data::ExtractionRequest;
use crate::ui::mpr_viewer::LoadedInstanceRef;
use crate::ui::tab_strip::{
    CLOSE_SIZE, Orientation, PAD_LEFT, PAD_RIGHT, TAB_HEIGHT, TAB_MAX_WIDTH, TAB_MIN_WIDTH,
    TEXT_CLOSE_GAP, TabPalette, draw_baseline, paint_tab_shape, strip_frame, tab_palette,
};

// The per-area title tab and the loading spinner are part of the shared tab
// visual toolkit; re-export them so existing `super::tabs::` call sites keep
// working.
pub(super) use crate::ui::tab_strip::{area_title_tab, show_loading_spinner};

use super::browser_tab::BrowserTab;
use super::types::{SpecializedViewAction, TabContent, ViewerTab};

pub(super) enum BrowserTabAction {
    Select(usize),
    Close(usize),
    NewTab,
}

/// Tab strip for the browser panel: one tab per open backend connection, plus
/// a trailing `[+]` mini-tab that opens a new (blank) browser tab. The last
/// remaining tab cannot be closed. Actions are returned for the caller to
/// apply after the strip has been drawn (deferred-mutation convention).
pub(super) fn show_browser_tab_strip(
    ui: &mut egui::Ui,
    tabs: &[BrowserTab],
    active: usize,
) -> Vec<BrowserTabAction> {
    let mut actions = Vec::new();
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut active_rect: Option<Rect> = None;
    let closable = tabs.len() > 1;

    ui.add_space(4.0);
    egui::ScrollArea::horizontal()
        .id_salt("browser_tab_scroll")
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for (i, tab) in tabs.iter().enumerate() {
                    let rect = draw_one_browser_tab(
                        ui,
                        i,
                        tab,
                        i == active,
                        closable,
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

#[allow(clippy::too_many_arguments)]
fn draw_one_browser_tab(
    ui: &mut egui::Ui,
    i: usize,
    tab: &BrowserTab,
    is_active: bool,
    closable: bool,
    pal: &TabPalette,
    font: &FontId,
    actions: &mut Vec<BrowserTabAction>,
) -> Rect {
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
            ui.id().with("browser_tab_close").with(tab.id),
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
    StartDelete {
        tab_idx: usize,
        request: crate::ui::delete_tab::ConfirmedDelete,
    },
    /// Open an attribute-viewer tab for an instance identified by its UIDs.
    /// Emitted when the user clicks "View" in the MPR sidebar's Loaded Instances section.
    OpenInstanceByUid(LoadedInstanceRef),
    ViewMlcLeaves(usize),
    ViewDoseReferences(usize),
    /// Apply a new RT Dose selection (indices into the viewer's
    /// `RtDoseSelection::available`) for the MPR tab at `tab_idx`.
    ApplyRtDoseSelection {
        tab_idx: usize,
        indices: Vec<usize>,
    },
}

pub(super) fn show_instance_tabs(
    tabs: &mut Vec<ViewerTab>,
    active_tab: &mut usize,
    position: TabBarPosition,
    fhir: &mut crate::app::fhir_state::FhirState,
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
    let mut close_others: Option<usize> = None;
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
                                &mut close_others,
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
                                &mut close_others,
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
        if let Some(keep) = close_others
            && keep < tabs.len()
        {
            tabs.swap(0, keep);
            tabs.truncate(1);
            *active_tab = 0;
        }
        if let Some(i) = clicked_tab {
            *active_tab = i;
        }
        show_active_tab_content(tabs, *active_tab, fhir, ui, &mut actions);
    });

    actions
}

/// Render the currently-active tab's content into the central view area.
fn show_active_tab_content(
    tabs: &mut [ViewerTab],
    active: usize,
    fhir: &mut crate::app::fhir_state::FhirState,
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
                                        .text(format!("Decoding: {loaded} / {frame_total} frames"))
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
                    if let Some(indices) = viewer
                        .rt_dose_selection
                        .as_mut()
                        .and_then(|s| s.pending_apply.take())
                    {
                        actions.push(TabAction::ApplyRtDoseSelection {
                            tab_idx: active,
                            indices,
                        });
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
            TabContent::Delete { viewer, .. } => {
                if let Some(request) = viewer.show_inline(ui) {
                    actions.push(TabAction::StartDelete {
                        tab_idx: active,
                        request,
                    });
                }
            }
            TabContent::DoseReference { loading: true, .. } => {
                show_loading_spinner(ui, "Loading dose references...");
            }
            TabContent::DoseReference { viewer, .. } => {
                viewer.show(ui);
            }
            TabContent::FhirNotifications { viewer } => {
                viewer.show(ui, fhir);
            }
            TabContent::FhirResource { loading: true, .. } => {
                show_loading_spinner(ui, "Fetching ImagingStudy...");
            }
            TabContent::FhirResource { viewer, .. } => {
                viewer.show(ui);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tab-strip rendering (drives the shared visual toolkit in `ui::tab_strip`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_tab_strip(
    ui: &mut egui::Ui,
    orientation: Orientation,
    tabs: &[ViewerTab],
    active_tab: usize,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    close_others: &mut Option<usize>,
    clicked_tab: &mut Option<usize>,
) {
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut active_rect: Option<Rect> = None;
    let tab_count = tabs.len();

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
                        tab_count,
                        active_tab == i,
                        &pal,
                        &font,
                        diff_targets,
                        actions,
                        close_idx,
                        close_others,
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
                    tab_count,
                    active_tab == i,
                    &pal,
                    &font,
                    diff_targets,
                    actions,
                    close_idx,
                    close_others,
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
    tab_count: usize,
    is_active: bool,
    pal: &TabPalette,
    font: &FontId,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    close_others: &mut Option<usize>,
    clicked_tab: &mut Option<usize>,
) -> Rect {
    let loading = tab_is_loading(tab);

    // ---- size + allocate ----
    // Size the tab to its label (plus padding / spinner / close button) with a
    // maximum cap, so tabs are only as wide as they need to be rather than all
    // sharing one fixed width. Vertical tabs additionally never exceed the
    // sidebar width.
    let natural = ui
        .painter()
        .layout_no_wrap(tab.label.clone(), font.clone(), pal.text_active)
        .size()
        .x;
    let leading = if loading { CLOSE_SIZE } else { 0.0 };
    let w = PAD_LEFT + leading + natural + TEXT_CLOSE_GAP + CLOSE_SIZE + PAD_RIGHT;
    let (min, max) = match orientation {
        // Sidebar tabs share a floor so the stacked column reads as a tidy list;
        // they still cap at the panel width so long labels elide.
        Orientation::Vertical => {
            let max = TAB_MAX_WIDTH.min(ui.available_width());
            (TAB_MIN_WIDTH.min(max), max)
        }
        // Top tabs hug their label — no floor, so a short "CT" tab stays narrow
        // instead of padding out to a fixed minimum; only the maximum is capped.
        Orientation::Horizontal => (0.0, TAB_MAX_WIDTH),
    };
    let size = Vec2::new(w.clamp(min, max), TAB_HEIGHT);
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
    let mut job = LayoutJob::single_section(
        tab.label.clone(),
        TextFormat::simple(font.clone(), text_color),
    );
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
    tab_context_menu(
        &body_resp,
        i,
        tab,
        tab_count,
        diff_targets,
        actions,
        close_idx,
        close_others,
    );

    rect
}

/// Right-click menu for a tab: the specialized/diff/trans-move actions that
/// used to sit behind the inline "..." button, plus a Close entry.
#[allow(clippy::too_many_arguments)]
fn tab_context_menu(
    resp: &egui::Response,
    i: usize,
    tab: &ViewerTab,
    tab_count: usize,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    close_others: &mut Option<usize>,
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
        if ui
            .add_enabled(tab_count > 1, egui::Button::new("Close all other tabs"))
            .clicked()
        {
            *close_others = Some(i);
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
        TabContent::Delete { .. } => false,
        TabContent::DoseReference { loading, .. } => *loading,
        TabContent::FhirNotifications { .. } => false,
        TabContent::FhirResource { loading, .. } => *loading,
    }
}

fn tab_hover_text(tab: &ViewerTab) -> String {
    match &tab.content {
        // Instances opened from the tree (`ViewInstanceAttributes`) carry an empty
        // `path` — the object is fetched through the backend rather than a known
        // file, for every backend including the local filesystem one — so
        // `file_name()` yields nothing there; fall back to the SOP UID rather than
        // showing an empty tooltip. Only directly-opened local files have a path.
        TabContent::Attribute { path, sop_uid, .. } => path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| sop_uid.clone()),
        TabContent::Mpr { series_uid, .. } => series_uid.clone(),
        TabContent::Diff {
            left_sop_uid,
            right_sop_uid,
            ..
        } => format!("{} vs {}", left_sop_uid, right_sop_uid),
        TabContent::StructuredReport { sop_uid, .. } => sop_uid.clone(),
        TabContent::ExtractData { viewer } => viewer.context_label.clone(),
        TabContent::CreateZip { viewer } => viewer.context_label.clone(),
        TabContent::Delete { viewer, .. } => viewer.context_label.clone(),
        TabContent::DoseReference { sop_uid, .. } => sop_uid.clone(),
        TabContent::FhirNotifications { .. } => "FHIR notifications".to_owned(),
        TabContent::FhirResource { study_uid, .. } => study_uid.clone(),
    }
}

fn tab_has_instance_menu(tab: &ViewerTab) -> bool {
    matches!(
        tab.content,
        TabContent::Attribute { .. } | TabContent::StructuredReport { .. }
    )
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
                let detail = path.file_name().unwrap_or_default().to_string_lossy();
                let label = if detail.is_empty() {
                    tab.label.clone()
                } else {
                    format!("{}: {}", tab.label, detail)
                };
                Some((idx, label))
            }
            TabContent::StructuredReport {
                loading, sop_uid, ..
            } if !*loading => Some((idx, format!("{}: {}", tab.label, sop_uid))),
            _ => None,
        })
        .collect()
}
