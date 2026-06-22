use egui::{Color32, RichText};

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

pub(super) fn show_instance_tabs(
    tabs: &mut Vec<ViewerTab>,
    active_tab: &mut usize,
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

    egui::Panel::left("instance_tab_bar")
        .resizable(true)
        .default_size(160.0)
        .min_size(80.0)
        .show_inside(ui, |ui| {
            // Without this the frame's outer_rect (which egui uses to persist the panel
            // width in PanelState) would shrink to the tab-label content width, causing
            // the panel to snap back on every mouse-release after a resize.
            ui.set_min_width(ui.available_width());
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("instance_tab_scroll")
                .show(ui, |ui| {
                    for (i, tab) in tabs.iter().enumerate() {
                        let is_active = *active_tab == i;
                        let loading = tab_is_loading(tab);
                        ui.horizontal(|ui| {
                            let close_resp = ui
                                .add(egui::Button::new("✕").small())
                                .on_hover_text("Close tab");
                            if close_resp.clicked() {
                                close_idx = Some(i);
                            }
                            if loading {
                                ui.add(egui::Spinner::new().size(14.0));
                                ui.label(&tab.label);
                            } else {
                                let hover = tab_hover_text(tab);
                                let label_resp = ui
                                    .selectable_label(is_active, &tab.label)
                                    .on_hover_text(hover);
                                if label_resp.clicked() {
                                    clicked_tab = Some(i);
                                }
                                if tab_has_instance_menu(tab) {
                                    ui.menu_button("...", |ui| {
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
                                                for (other_idx, other_label) in &diff_targets {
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
                                    });
                                }
                            }
                        });
                    }
                });
        });

    egui::CentralPanel::default().show_inside(ui, |ui| {
        if let Some(idx) = close_idx {
            tabs.remove(idx);
            if !tabs.is_empty() && *active_tab >= tabs.len() {
                *active_tab = tabs.len() - 1;
            }
        }
        if let Some(i) = clicked_tab {
            *active_tab = i;
        }
        if let Some(tab) = tabs.get_mut(*active_tab) {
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
                            tab_idx: *active_tab,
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
    });

    actions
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
