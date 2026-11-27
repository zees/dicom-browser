use log::{debug, warn};

use super::super::DicomBrowserApp;
use super::super::tabs::TabAction;
use super::super::types::{DiffSource, TabContent};
use crate::ui::tree_view::TreeAction;

impl DicomBrowserApp {
    /// Cycle the active viewer tab with Ctrl-Tab (forward) / Ctrl-Shift-Tab
    /// (backward), wrapping around the ends. Only active when the Viewer section
    /// is visible and holds more than one tab. The two shortcuts are consumed so
    /// they never fall through to egui's Tab focus navigation.
    pub(super) fn handle_viewer_tab_shortcuts(&mut self, ctx: &egui::Context) {
        if !self.show_viewer || self.instance_tabs.len() < 2 {
            return;
        }
        // Cycle within the patient tab on screen — the other patients' tabs are
        // not visible, so stepping into them would look like the strip jumped.
        let visible: Vec<usize> = super::super::tabs::derive_groups(&self.instance_tabs)
            .into_iter()
            .find(|g| g.tabs.contains(&self.active_tab))
            .map(|g| g.tabs)
            .unwrap_or_default();
        let n = visible.len();
        if n < 2 {
            return;
        }
        let (forward, backward) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::CTRL, egui::Key::Tab),
                i.consume_key(
                    egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                    egui::Key::Tab,
                ),
            )
        });
        let Some(pos) = visible.iter().position(|&i| i == self.active_tab) else {
            return;
        };
        if forward {
            self.active_tab = visible[(pos + 1) % n];
        } else if backward {
            self.active_tab = visible[(pos + n - 1) % n];
        }
    }

    /// Ctrl+1..9 jump directly to the Nth browser tab (backend) in the tree view.
    /// Ctrl+9 always selects the last tab; out-of-range digits are ignored.
    pub(super) fn handle_browser_tab_shortcuts(&mut self, ctx: &egui::Context) {
        let n = self.browser_tabs.len();
        if !self.show_browser || n < 2 {
            return;
        }
        const DIGITS: [egui::Key; 9] = [
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::Num4,
            egui::Key::Num5,
            egui::Key::Num6,
            egui::Key::Num7,
            egui::Key::Num8,
            egui::Key::Num9,
        ];
        let pressed = ctx.input_mut(|i| {
            DIGITS
                .iter()
                .position(|&key| i.consume_key(egui::Modifiers::CTRL, key))
        });
        if let Some(digit) = pressed {
            // Digit 9 (index 8) maps to the last tab; others index directly.
            let idx = if digit == 8 { n - 1 } else { digit };
            if idx < n {
                self.activate_browser_tab(idx);
            }
        }
    }

    pub(super) fn handle_tab_actions(&mut self, actions: Vec<TabAction>, ui: &mut egui::Ui) {
        for action in actions {
            match action {
                TabAction::ViewRegistration(tab_idx) => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let source = match &tab.content {
                        TabContent::Attribute { diff_source, .. } => diff_source.clone(),
                        _ => continue,
                    };

                    match source {
                        DiffSource::Remote { selection, .. } => {
                            if let Some((pi, si, ri, ii)) =
                                self.find_instance_indices_by_selection(&selection)
                            {
                                self.open_remote_registration_view(pi, si, ri, ii, ui.ctx());
                            } else {
                                self.status =
                                    "Could not resolve the selected registration instance."
                                        .to_owned();
                            }
                        }
                        DiffSource::Local { sop_uid, .. } => {
                            if let Some((pi, si, ri, ii)) =
                                self.find_instance_indices_by_sop_uid(&sop_uid)
                            {
                                self.open_remote_registration_view(pi, si, ri, ii, ui.ctx());
                            } else {
                                self.status = "View Registration needs the referenced image series loaded from a backend; it can't be shown from a standalone file.".to_owned();
                            }
                        }
                    }
                }
                TabAction::ViewStructuredReport(tab_idx) => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let source = match &tab.content {
                        TabContent::Attribute { diff_source, .. } => diff_source.clone(),
                        _ => continue,
                    };

                    match source {
                        DiffSource::Remote { selection, .. } => {
                            if let Some((pi, si, ri, ii)) =
                                self.find_instance_indices_by_selection(&selection)
                            {
                                self.open_remote_structured_report_view(pi, si, ri, ii, ui.ctx());
                            } else {
                                self.status =
                                    "Could not resolve the selected structured report instance."
                                        .to_owned();
                            }
                        }
                        DiffSource::Local { path, .. } => {
                            self.open_local_structured_report_file(path);
                        }
                    }
                }
                TabAction::ViewPdf(tab_idx) => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let source = match &tab.content {
                        TabContent::Attribute { diff_source, .. } => diff_source.clone(),
                        _ => continue,
                    };
                    let label = tab.label.clone();
                    self.open_pdf_view(source, label, ui.ctx());
                }
                TabAction::OpenPdfExternally(tab_idx) => self.open_tab_pdf_externally(tab_idx),
                TabAction::ViewInstanceAttributes(tab_idx) => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let source = match &tab.content {
                        TabContent::StructuredReport { diff_source, .. }
                        | TabContent::EncapsulatedPdf { diff_source, .. } => diff_source.clone(),
                        _ => continue,
                    };

                    match source {
                        DiffSource::Remote { selection, .. } => {
                            if let Some((pi, si, ri, ii)) =
                                self.find_instance_indices_by_selection(&selection)
                            {
                                self.handle_tree_actions(
                                    vec![TreeAction::ViewInstanceAttributes(pi, si, ri, ii)],
                                    ui,
                                );
                            } else {
                                self.status =
                                    "Could not resolve the selected instance in the tree."
                                        .to_owned();
                            }
                        }
                        DiffSource::Local { path, .. } => {
                            self.open_local_instance_attributes(path);
                        }
                    }
                }
                TabAction::SetDiffBase(tab_idx) => {
                    let Some(source) = self.diff_source_for_tab(tab_idx) else {
                        self.status = "The selected tab is not ready for diff yet.".to_owned();
                        continue;
                    };
                    self.status = format!("Diff file A selected: {}", source.label());
                    self.diff_base = Some(source);
                }
                TabAction::CompareWithDiffBase(tab_idx) => {
                    let Some(base) = self.diff_base.clone() else {
                        self.status = "No diff file A selected yet.".to_owned();
                        continue;
                    };
                    let Some(right) = self.diff_source_for_tab(tab_idx) else {
                        self.status = "The selected tab is not ready for diff yet.".to_owned();
                        continue;
                    };
                    self.open_diff_between(base, right, ui.ctx());
                }
                TabAction::CompareWithOpenTab {
                    current_idx,
                    other_idx,
                } => {
                    let Some(current) = self.diff_source_for_tab(current_idx) else {
                        self.status = "The selected tab is not ready for diff yet.".to_owned();
                        continue;
                    };
                    let Some(other) = self.diff_source_for_tab(other_idx) else {
                        self.status =
                            "The selected open file is not ready for diff yet.".to_owned();
                        continue;
                    };
                    self.open_diff_between(other, current, ui.ctx());
                }
                TabAction::OpenTransMove(tab_idx) => {
                    let Some(source) = self.diff_source_for_tab(tab_idx) else {
                        self.status =
                            "The selected tab is not ready for Trans-Move yet.".to_owned();
                        warn!("[TAB] Trans-Move ignored: tab {tab_idx} not ready");
                        continue;
                    };
                    match source {
                        DiffSource::Remote { selection, .. } => {
                            debug!(
                                "[TAB] Trans-Move requested for remote instance: study={} series={} sop={}",
                                selection.study_uid, selection.series_uid, selection.sop_uid,
                            );
                            if let Some(spec) = self.build_trans_move_spec_for_selection(&selection)
                            {
                                let Some(backend) =
                                    self.browser_tabs[self.active_browser].backend.as_ref()
                                else {
                                    self.status =
                                        "Trans-Move: no active source backend.".to_owned();
                                    ui.ctx().request_repaint();
                                    continue;
                                };
                                let first_addr = self
                                    .address_bar
                                    .history
                                    .first()
                                    .map(|c| c.address().to_owned());
                                self.status = format!("Opening Trans-Move for {}", selection.label);
                                self.trans_move_dialog.open_for(
                                    spec,
                                    crate::backend::trans_move::TransMoveSource::Backend(
                                        std::sync::Arc::clone(backend),
                                    ),
                                    first_addr.as_deref(),
                                );
                                ui.ctx().request_repaint();
                            } else {
                                self.status = format!(
                                    "Could not resolve the tab instance for Trans-Move: {}",
                                    selection.label,
                                );
                                warn!(
                                    "[TAB] Trans-Move resolve failed: study={} series={} sop={}",
                                    selection.study_uid, selection.series_uid, selection.sop_uid,
                                );
                                ui.ctx().request_repaint();
                            }
                        }
                        DiffSource::Local { path, label, .. } => {
                            match self.build_local_send_context(&path, &label) {
                                Ok((spec, source)) => {
                                    let first_addr = self
                                        .address_bar
                                        .history
                                        .first()
                                        .map(|c| c.address().to_owned());
                                    self.status = format!("Opening Send dialog for {}", label);
                                    self.trans_move_dialog.open_for(
                                        spec,
                                        source,
                                        first_addr.as_deref(),
                                    );
                                    debug!(
                                        "[TAB] Send requested for local file: {}",
                                        path.display(),
                                    );
                                }
                                Err(error) => {
                                    self.status = error.clone();
                                    log::error!(
                                        "[TAB] Send setup failed for local file {}: {}",
                                        path.display(),
                                        error,
                                    );
                                }
                            }
                            ui.ctx().request_repaint();
                        }
                    }
                }
                TabAction::FindInTree(tab_idx) => self.find_tab_instance_in_tree(tab_idx, ui.ctx()),
                TabAction::DownloadInstance(tab_idx) => {
                    let Some(source) = self.diff_source_for_tab(tab_idx) else {
                        self.status = "The selected tab is not ready for download yet.".to_owned();
                        continue;
                    };
                    self.download_tab_instance(source, ui.ctx());
                }
                TabAction::OpenInstanceByUid { tab_idx, inst } => {
                    if self.browser_tabs[self.active_browser].backend.is_none() {
                        self.status = "No active backend".to_owned();
                        continue;
                    }
                    // File the new tab under the patient of the viewer the
                    // "View" button was clicked in.
                    let group = self
                        .instance_tabs
                        .get(tab_idx)
                        .map(|t| t.group.clone())
                        .unwrap_or_default();
                    let already_open = self.instance_tabs.iter().position(|t| {
                        matches!(&t.content, super::super::types::TabContent::Attribute { sop_uid: u, .. } if *u == inst.sop_uid)
                    });
                    if let Some(idx) = already_open {
                        self.active_tab = idx;
                        self.show_viewer = true;
                        continue;
                    }
                    let diff_label = {
                        let tail_start = inst.sop_uid.len().saturating_sub(8);
                        format!("{} …{}", inst.modality, &inst.sop_uid[tail_start..])
                    };
                    let (tab_idx, tab_id) = self.push_tab(super::super::types::ViewerTabInit {
                        origin_address: self.active_origin_address(),
                        group: group.clone(),
                        label: inst.modality.clone(),
                        detail: None,
                        content: super::super::types::TabContent::Attribute {
                            sop_uid: inst.sop_uid.clone(),
                            path: std::path::PathBuf::new(),
                            diff_source: DiffSource::Remote {
                                selection: super::super::types::DiffSelection {
                                    study_uid: inst.study_uid.clone(),
                                    series_uid: inst.series_uid.clone(),
                                    sop_uid: inst.sop_uid.clone(),
                                    sop_class_uid: inst.sop_class_uid.clone(),
                                    label: diff_label,
                                },
                                backend: std::sync::Arc::clone(
                                    self.browser_tabs[self.active_browser]
                                        .backend
                                        .as_ref()
                                        .unwrap(),
                                ),
                                group,
                            },
                            specialized_view:
                                super::super::types::SpecializedViewAction::for_instance(
                                    &inst.modality,
                                    &inst.sop_class_uid,
                                ),
                            viewer: Box::new(
                                crate::ui::attribute_editor::AttributeEditorDialog::default(),
                            ),
                            loading: true,
                            edit: self.edit_target_of(self.active_browser),
                        },
                    });
                    self.active_tab = tab_idx;
                    self.show_viewer = true;
                    let tx = self.task_tx.clone();
                    let ctx2 = ui.ctx().clone();
                    let backend = std::sync::Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    );
                    let edit_store = self.browser_tabs[self.active_browser].edit_backend.clone();
                    let series_desc = inst.modality.clone();
                    std::thread::spawn(move || {
                        let (result, raw) = crate::app::tree_actions::retrieve_for_view(
                            &*backend,
                            &inst.study_uid,
                            &inst.series_uid,
                            &inst.sop_uid,
                            &inst.sop_class_uid,
                        );
                        let edit_path = crate::app::attr_edit::locate_for_edit(
                            edit_store.as_ref(),
                            &inst.study_uid,
                            &inst.series_uid,
                            &inst.sop_uid,
                        );
                        let _ = tx.send(super::super::types::TaskResult::InstanceFileReady {
                            series_desc,
                            inst_num: String::new(),
                            tab_id,
                            result,
                            edit_path,
                            raw,
                        });
                        ctx2.request_repaint();
                    });
                }
                TabAction::ViewMlcLeaves {
                    tab_idx,
                    beam_number,
                } => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let source = match &tab.content {
                        TabContent::Attribute { diff_source, .. } => diff_source.clone(),
                        _ => continue,
                    };
                    match source {
                        DiffSource::Remote {
                            selection: sel,
                            backend,
                            group,
                        } => {
                            self.open_mlc_viewer(
                                ui.ctx(),
                                backend,
                                sel.study_uid,
                                sel.series_uid,
                                sel.sop_uid,
                                sel.sop_class_uid,
                                group,
                                beam_number,
                            );
                        }
                        // Plans loaded from disk aren't in any backend — open the
                        // file directly by path instead.
                        DiffSource::Local {
                            sop_uid,
                            path,
                            group,
                            ..
                        } => {
                            self.open_local_mlc_viewer(ui.ctx(), sop_uid, path, group, beam_number);
                        }
                    }
                    self.status = "Loading MLC leaves…".to_owned();
                }
                TabAction::ViewDoseReferences(tab_idx) => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let source = match &tab.content {
                        TabContent::Attribute { diff_source, .. } => diff_source.clone(),
                        _ => continue,
                    };
                    match source {
                        DiffSource::Remote {
                            selection: sel,
                            group,
                            ..
                        } => {
                            if self.browser_tabs[self.active_browser].backend.is_none() {
                                self.status = "No active backend".to_owned();
                                continue;
                            }
                            self.open_dose_ref_viewer(
                                ui.ctx(),
                                sel.study_uid,
                                sel.series_uid,
                                sel.sop_uid,
                                sel.sop_class_uid,
                                group,
                            );
                        }
                        // Plans loaded from disk aren't in any backend — open the
                        // file directly by path instead.
                        DiffSource::Local {
                            sop_uid,
                            path,
                            group,
                            ..
                        } => {
                            self.open_local_dose_ref_viewer(ui.ctx(), sop_uid, path, group);
                        }
                    }
                    self.status = "Loading dose references…".to_owned();
                }
                TabAction::ApplyRtDoseSelection { tab_idx, indices } => {
                    let Some(backend) = self.browser_tabs[self.active_browser]
                        .backend
                        .as_ref()
                        .map(std::sync::Arc::clone)
                    else {
                        self.status = "No active backend".to_owned();
                        continue;
                    };
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let tab_id = tab.id;
                    let TabContent::Mpr { viewer, .. } = &tab.content else {
                        continue;
                    };
                    let Some(sel) = viewer.rt_dose_selection.as_ref() else {
                        continue;
                    };
                    // Resolve indices → dose infos; pass along cached grids so
                    // already-decoded doses are not fetched again.
                    let selection: Vec<(usize, crate::model::RtDoseInfo)> = indices
                        .iter()
                        .filter_map(|&i| sel.available.get(i).map(|d| (i, d.clone())))
                        .collect();
                    if selection.is_empty() {
                        continue;
                    }
                    let cached: std::collections::HashMap<String, crate::model::DecodedDose> =
                        selection
                            .iter()
                            .filter_map(|(_, d)| {
                                viewer
                                    .dose_grid_cache
                                    .get(&d.sop_uid)
                                    .map(|g| (d.sop_uid.clone(), g.clone()))
                            })
                            .collect();
                    let as_primary = sel.as_primary;
                    let placement = viewer.dose_placement.clone();
                    let tx = self.task_tx.clone();
                    let ctx2 = ui.ctx().clone();
                    std::thread::spawn(move || {
                        super::super::dose_worker::load_dose_selection(
                            backend,
                            selection,
                            cached,
                            as_primary,
                            placement,
                            // The tab's image is already up.
                            super::super::dose_worker::FirstImageGate::open(),
                            tab_id,
                            tx,
                            ctx2,
                        );
                    });
                    self.status = "Loading dose selection…".to_owned();
                }
                TabAction::LoadBaseImageSet {
                    tab_idx,
                    study_uid,
                    series_uid,
                } => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.start_base_set_load(tab_id, study_uid, series_uid, ui.ctx());
                    }
                }
                TabAction::LoadRtImages { tab_idx, images } => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.start_rt_image_loads(tab_id, images, ui.ctx());
                    }
                }
                TabAction::PhantomPreview(recipe) => {
                    self.open_phantom_preview(*recipe, ui.ctx());
                }
                TabAction::PhantomExport(request) => {
                    self.start_phantom_export(*request, ui.ctx());
                }
                TabAction::Trace { tab_idx, action } => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.handle_trace_action(tab_id, action);
                    }
                }
                TabAction::MetaImageList { tab_idx, action } => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.handle_metaimage_list_action(tab_id, action);
                    }
                }
                TabAction::AddMetaImageLabelMap(tab_idx) => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.pick_metaimage_label_map(tab_id);
                    }
                }
                TabAction::ConvertMetaImage(tab_idx) => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.convert_metaimage_tab(tab_id);
                    }
                }
                TabAction::StartExtraction { tab_idx, request } => {
                    use crate::app::extract_data_worker::{
                        ScopeRequest, parse_tag_string, run_extraction,
                    };
                    use crate::model::extract_data::ExtractionScope;
                    use std::sync::Arc;

                    let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref()
                    else {
                        self.status = "Extract Data: no active backend.".to_owned();
                        continue;
                    };
                    let parsed_tags: Vec<Option<dicom_core::Tag>> = request
                        .tags
                        .iter()
                        .map(|t| parse_tag_string(&t.tag))
                        .collect();
                    let scope_req = match request.scope {
                        ExtractionScope::Study { pi, si } => ScopeRequest::Study {
                            study_uid: self.browser_tabs[self.active_browser].patients[pi].studies
                                [si]
                                .study_instance_uid
                                .clone(),
                        },
                        ExtractionScope::Series { pi, si, ri } => {
                            let study =
                                &self.browser_tabs[self.active_browser].patients[pi].studies[si];
                            ScopeRequest::Series {
                                study_uid: study.study_instance_uid.clone(),
                                series_uid: study.series[ri].series_instance_uid.clone(),
                            }
                        }
                    };
                    let (tx, rx) = std::sync::mpsc::channel();
                    if let Some(super::super::types::TabContent::ExtractData { viewer }) =
                        self.instance_tabs.get_mut(tab_idx).map(|t| &mut t.content)
                    {
                        viewer.receive_results(rx);
                    }
                    let backend = Arc::clone(backend);
                    let ctx_clone = ui.ctx().clone();
                    std::thread::spawn(move || {
                        run_extraction(backend, scope_req, parsed_tags, tx, ctx_clone);
                    });
                }
                TabAction::StartDelete { tab_idx, request } => {
                    use crate::app::delete_worker::run_delete_worker;
                    use std::sync::Arc;

                    // Use the backend captured when the Delete tab was opened —
                    // the active browser tab may have changed since.
                    let Some(super::super::types::TabContent::Delete {
                        viewer,
                        backend,
                        browser_id,
                        ..
                    }) = self.instance_tabs.get_mut(tab_idx).map(|t| &mut t.content)
                    else {
                        self.status = "Delete: no delete-capable backend.".to_owned();
                        continue;
                    };
                    let (tx, rx) = std::sync::mpsc::channel();
                    viewer.receive_results(rx);
                    let delete_backend = Arc::clone(backend);
                    let browser_id = *browser_id;
                    let instance_cache = self
                        .browser_idx_by_id(browser_id)
                        .and_then(|bi| self.tab_instance_cache(bi));
                    let task_tx = self.task_tx.clone();
                    let ctx_clone = ui.ctx().clone();
                    std::thread::spawn(move || {
                        run_delete_worker(
                            delete_backend,
                            instance_cache,
                            browser_id,
                            request,
                            tx,
                            task_tx,
                            ctx_clone,
                        );
                    });
                }
                TabAction::Selection { tab_idx, request } => {
                    self.handle_selection_request(tab_idx, request, ui);
                }
                TabAction::StartAnonymize { tab_idx, request } => {
                    use crate::app::anonymize_worker::run_anonymize_worker;
                    use std::sync::Arc;

                    // Use the backend captured when the tab was opened — the
                    // active browser tab may have changed since, and a
                    // *replace the originals* run must target the archive the
                    // scope was read from.
                    let Some(super::super::types::TabContent::Anonymize {
                        viewer,
                        backend,
                        browser_id,
                        ..
                    }) = self.instance_tabs.get_mut(tab_idx).map(|t| &mut t.content)
                    else {
                        self.status = "Anonymize: the tab is gone.".to_owned();
                        continue;
                    };
                    let (tx, rx) = std::sync::mpsc::channel();
                    viewer.set_run_channel(rx, request.items.len());
                    let backend = Arc::clone(backend);
                    let browser_id = *browser_id;
                    let task_tx = self.task_tx.clone();
                    let ctx_clone = ui.ctx().clone();
                    // A *replace* run re-indexes what it rewrote through the
                    // folder connection it came from, and updates every tree
                    // open on that folder (plan-56 §2).
                    let rewrite_targets = self
                        .browser_idx_by_id(browser_id)
                        .and_then(|bi| {
                            let tab = &self.browser_tabs[bi];
                            let store = tab.edit_backend.clone()?;
                            let root = store.root();
                            Some(super::super::types::RewriteTargets {
                                reindex: Some(store),
                                targets: self.save_tree_targets(&root),
                            })
                        })
                        .unwrap_or_default();
                    std::thread::spawn(move || {
                        run_anonymize_worker(
                            backend,
                            browser_id,
                            *request,
                            rewrite_targets,
                            tx,
                            task_tx,
                            ctx_clone,
                        );
                    });
                }
                TabAction::PatientOverview { tab_idx, action } => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.handle_patient_overview_action(tab_id, action, ui);
                    }
                }
                TabAction::ModifyTool { tab_idx, request } => {
                    self.handle_modify_tool(tab_idx, *request, ui);
                }
                TabAction::DefaceSpec {
                    tab_idx,
                    target,
                    spec,
                } => {
                    self.deliver_deface_spec(tab_idx, target, *spec, ui);
                }
                TabAction::DefaceNoFace {
                    tab_idx,
                    target,
                    for_uid,
                } => {
                    self.deliver_no_face(tab_idx, target, for_uid);
                }
                TabAction::AttributeEdit { tab_idx, request } => {
                    self.handle_attribute_edit_request(tab_idx, request, ui.ctx());
                }
                TabAction::PatientOverviewTree { tab_idx, actions } => {
                    let Some(tab) = self.instance_tabs.get(tab_idx) else {
                        continue;
                    };
                    let TabContent::PatientOverview { browser_id, .. } = &tab.content else {
                        continue;
                    };
                    // Card actions carry tree indices (`pi`/`si`/`ri`) that only
                    // resolve against the browser tab this overview was opened
                    // from — every `TreeAction` handler implicitly addresses
                    // `self.active_browser`, so make that the origin tab before
                    // dispatching, exactly as clicking that tab's row would.
                    if let Some(bi) = self.browser_idx_by_id(*browser_id) {
                        self.activate_browser_tab(bi);
                    }
                    self.handle_tree_actions(actions, ui);
                }
            }
        }
    }
}
