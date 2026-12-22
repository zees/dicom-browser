use egui::{Color32, RichText};

use crate::app::types::{TabContent, ViewerTab};
use crate::ui::tab_strip::show_loading_spinner;

use super::instance_tab_strip::TabAction;

/// Render the currently-active tab's content into the central view area.
pub(super) fn show_active_tab_content(
    tabs: &mut [ViewerTab],
    active: usize,
    fhir: &mut crate::app::fhir_state::FhirState,
    overview_ctx: Option<crate::ui::patient_overview::PatientOverviewCtx<'_>>,
    ui: &mut egui::Ui,
    actions: &mut Vec<TabAction>,
) {
    // Which tabs exist this frame: the defacing hand-off addresses tabs by id
    // and must know when its peer has been closed (plan-57 §6).
    let open_ids: std::collections::HashSet<crate::app::TabId> =
        tabs.iter().map(|t| t.id).collect();
    if let Some(tab) = tabs.get_mut(active) {
        if tab.source_changed {
            let mut dismiss = false;
            egui::Frame::new()
                .fill(ui.visuals().warn_fg_color.gamma_multiply(0.15))
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(
                                "⚠ Data shown here was changed on disk by the attribute editor \
                                 after this tab loaded it. Close and reopen the tab to see it.",
                            )
                            .color(ui.visuals().warn_fg_color),
                        );
                        dismiss = ui.small_button("Dismiss").clicked();
                    });
                });
            if dismiss {
                tab.source_changed = false;
            }
        }
        // A failed retrieval leaves nothing to show but the reason; the empty
        // viewer behind it would read as an empty object.
        if let Some(error) = &tab.load_error {
            ui.add_space(12.0);
            egui::Frame::new()
                .fill(ui.visuals().error_fg_color.gamma_multiply(0.12))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("⚠ {error}")).color(ui.visuals().error_fg_color),
                        )
                        .selectable(true)
                        .wrap(),
                    );
                });
            return;
        }
        match &mut tab.content {
            TabContent::PatientOverview {
                viewer,
                series_queue,
                ..
            } => {
                // `overview_ctx` is `None` only when this tab's origin browser
                // tab was resolved to a different content type somehow — never
                // in practice, since the caller peeked at this same `content`
                // to decide whether to build it. Falls back to an empty,
                // read-only context rather than skipping the render.
                let ctx = overview_ctx.unwrap_or(crate::ui::patient_overview::PatientOverviewCtx {
                    patients: &[],
                    pi: None,
                    has_delete_backend: false,
                    thumbs_running: false,
                    stale: false,
                });
                let output = crate::ui::patient_overview::show_patient_overview(ui, viewer, ctx);
                // Tell the thumbnail pool what is on screen, so those cards are
                // fetched first.
                if let Some(queue) = series_queue.as_ref() {
                    queue.set_visible(output.visible_series);
                }
                if !output.tree_actions.is_empty() {
                    actions.push(TabAction::PatientOverviewTree {
                        tab_idx: active,
                        actions: output.tree_actions,
                    });
                }
                for action in output.actions {
                    actions.push(TabAction::PatientOverview {
                        tab_idx: active,
                        action,
                    });
                }
            }
            TabContent::Attribute { loading: true, .. } => {
                show_loading_spinner(ui, "Fetching instance...");
            }
            TabContent::Radial { viewer, .. } => viewer.show(ui),
            TabContent::RtImages { viewer, .. } => viewer.show(ui),
            TabContent::Attribute { viewer, .. } => {
                // A double-clicked beam row in the RT Plan overview opens the
                // MLC viewer, exactly as the tab menu's "View MLC Leaves" does.
                if let Some(request) = viewer.show_inline(ui) {
                    actions.push(TabAction::ViewMlcLeaves {
                        tab_idx: active,
                        beam_number: request.beam_number,
                    });
                }
                if let Some(request) = viewer.take_edit_request() {
                    actions.push(TabAction::AttributeEdit {
                        tab_idx: active,
                        request,
                    });
                }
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
                            viewer.show_object_downloads(ui);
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
                    // RT objects outlive the image progress above: a dose can
                    // land minutes after the last image.
                    viewer.show_object_downloads(ui);
                    viewer.deface.target_open = viewer
                        .deface
                        .target
                        .is_some_and(|id| open_ids.contains(&id));
                    viewer.show(ui);
                    if let Some(out) = viewer.take_deface_outgoing() {
                        actions.push(TabAction::DefaceSpec {
                            tab_idx: active,
                            target: out.target,
                            spec: Box::new(out.spec),
                        });
                    }
                    if let Some(confirmed) = viewer.take_deface_no_face() {
                        actions.push(TabAction::DefaceNoFace {
                            tab_idx: active,
                            target: confirmed.target,
                            for_uid: confirmed.for_uid,
                        });
                    }
                    if let Some(inst) = viewer.pending_open_instance.take() {
                        actions.push(TabAction::OpenInstanceByUid {
                            tab_idx: active,
                            inst,
                        });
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
                    if let Some((study_uid, series_uid)) = viewer.take_pending_base_load() {
                        actions.push(TabAction::LoadBaseImageSet {
                            tab_idx: active,
                            study_uid,
                            series_uid,
                        });
                    }
                    let images = viewer.take_pending_rt_image_loads();
                    if !images.is_empty() {
                        actions.push(TabAction::LoadRtImages {
                            tab_idx: active,
                            images,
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
            TabContent::EncapsulatedPdf { loading: true, .. } => {
                show_loading_spinner(ui, "Fetching PDF instance...");
            }
            TabContent::EncapsulatedPdf { viewer, .. } => {
                if let Some(crate::ui::pdf_viewer::PdfViewerAction::OpenExternally) =
                    viewer.show(ui)
                {
                    actions.push(TabAction::OpenPdfExternally(active));
                }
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
            TabContent::ExtractData { viewer, .. } => {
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
            TabContent::Query { viewer } => {
                if let Some(request) = viewer.show_inline(ui) {
                    actions.push(TabAction::Query {
                        tab_idx: active,
                        request,
                    });
                }
            }
            TabContent::Selection { viewer, .. } => {
                if let Some(request) = viewer.show_inline(ui) {
                    actions.push(TabAction::Selection {
                        tab_idx: active,
                        request,
                    });
                }
            }
            TabContent::Phantom { viewer } => {
                use crate::ui::phantom_tab::PhantomRequest;
                match viewer.show_inline(ui) {
                    Some(PhantomRequest::Preview(recipe)) => {
                        actions.push(TabAction::PhantomPreview(recipe));
                    }
                    Some(PhantomRequest::Export(request)) => {
                        actions.push(TabAction::PhantomExport(request));
                    }
                    Some(PhantomRequest::FindSource(sop_uid)) => {
                        actions.push(TabAction::PhantomFindSource {
                            tab_idx: active,
                            sop_uid,
                        });
                    }
                    None => {}
                }
            }
            TabContent::Trace { viewer, .. } => {
                if let Some(action) = viewer.show(ui) {
                    actions.push(TabAction::Trace {
                        tab_idx: active,
                        action,
                    });
                }
            }
            TabContent::MetaImageList { viewer } => {
                if let Some(action) = viewer.show(ui) {
                    actions.push(TabAction::MetaImageList {
                        tab_idx: active,
                        action,
                    });
                }
            }
            TabContent::Anonymize { viewer, .. } => {
                use crate::ui::anonymize_tab::TabRequest;
                viewer.set_open_tabs(open_ids);
                if let Some(request) = viewer.show_inline(ui) {
                    actions.push(match request {
                        TabRequest::Run(request) => TabAction::StartAnonymize {
                            tab_idx: active,
                            request: Box::new(request),
                        },
                        request => TabAction::ModifyTool {
                            tab_idx: active,
                            request: Box::new(request),
                        },
                    });
                }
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
            TabContent::MlcLeaves { loading: true, .. } => {
                show_loading_spinner(ui, "Loading MLC leaf positions...");
            }
            TabContent::MlcLeaves { viewer, .. } => {
                viewer.show(ui);
            }
            TabContent::FhirNotifications { viewer } => {
                // Viewing the tab clears the unread badge.
                fhir.mark_read();
                if let Some(request) = viewer.show(ui, &fhir.inbox()) {
                    fhir.request_patient(&request);
                    ui.ctx().request_repaint();
                }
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
