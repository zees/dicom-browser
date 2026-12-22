use crate::app::spawn::{spawn_stream, spawn_task};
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

    /// Tree View shortcuts that are not tied to the pointer's position:
    ///
    /// - Ctrl+Shift+D opens / closes the split Tree View (plan-81);
    /// - F6 moves focus to the other pane while split;
    /// - Ctrl+1..9 jump directly to the Nth browser tab (backend) of the
    ///   focused pane. Ctrl+9 always selects the pane's last tab; out-of-range
    ///   digits are ignored.
    pub(super) fn handle_browser_tab_shortcuts(&mut self, ctx: &egui::Context) {
        if !self.show_browser {
            return;
        }
        let (toggle_split, other_pane) = ctx.input_mut(|i| {
            (
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::D,
                ),
                self.tree_split.is_some() && i.consume_key(egui::Modifiers::NONE, egui::Key::F6),
            )
        });
        if toggle_split {
            self.set_tree_split(self.tree_split.is_none());
        } else if other_pane {
            self.focus_other_pane();
        }

        let in_pane = super::super::tree_split::pane_tabs(&self.browser_tabs, self.focused_pane());
        let n = in_pane.len();
        if n < 2 {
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
            let pos = if digit == 8 { n - 1 } else { digit };
            if let Some(&idx) = in_pane.get(pos) {
                self.activate_browser_tab(idx);
            }
        }
    }

    pub(super) fn handle_tab_actions(&mut self, actions: Vec<TabAction>, ui: &mut egui::Ui) {
        for action in actions {
            match action {
                TabAction::ViewRegistration(tab_idx) => {
                    self.open_tab_registration(tab_idx);
                }
                TabAction::ViewStructuredReport(tab_idx) => {
                    self.open_tab_structured_report(tab_idx);
                }
                TabAction::ViewPdf(tab_idx) => {
                    self.open_tab_pdf_view(tab_idx);
                }
                TabAction::OpenPdfExternally(tab_idx) => self.open_tab_pdf_externally(tab_idx),
                TabAction::ViewInstanceAttributes(tab_idx) => {
                    self.open_tab_instance_attributes(tab_idx, ui);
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
                    self.compare_tab_with_diff_base(tab_idx);
                }
                TabAction::CompareWithOpenTab {
                    current_idx,
                    other_idx,
                } => {
                    self.compare_tab_with_open_tab(current_idx, other_idx);
                }
                TabAction::OpenTransMove(tab_idx) => {
                    self.open_tab_trans_move(tab_idx, ui.ctx());
                }
                TabAction::FindInTree(tab_idx) => self.find_tab_instance_in_tree(tab_idx),
                TabAction::DownloadInstance(tab_idx) => {
                    let Some(source) = self.diff_source_for_tab(tab_idx) else {
                        self.status = "The selected tab is not ready for download yet.".to_owned();
                        continue;
                    };
                    self.download_tab_instance(source, ui.ctx());
                }
                TabAction::OpenInstanceByUid { tab_idx, inst } => {
                    self.open_mpr_loaded_instance(tab_idx, inst);
                }
                TabAction::ViewMlcLeaves {
                    tab_idx,
                    beam_number,
                } => {
                    self.open_tab_mlc_leaves(tab_idx, beam_number);
                }
                TabAction::ViewDoseReferences(tab_idx) => {
                    self.open_tab_dose_references(tab_idx);
                }
                TabAction::ApplyRtDoseSelection { tab_idx, indices } => {
                    self.apply_rt_dose_selection(tab_idx, indices);
                }
                TabAction::LoadBaseImageSet {
                    tab_idx,
                    study_uid,
                    series_uid,
                } => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.start_base_set_load(tab_id, study_uid, series_uid);
                    }
                }
                TabAction::LoadRtImages { tab_idx, images } => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.start_rt_image_loads(tab_id, images);
                    }
                }
                TabAction::PhantomPreview(recipe) => {
                    self.open_phantom_preview(*recipe);
                }
                TabAction::PhantomExport(request) => {
                    self.start_phantom_export(*request, ui.ctx());
                }
                TabAction::PhantomFindSource { tab_idx, sop_uid } => {
                    if let Some(tab_id) = self.instance_tabs.get(tab_idx).map(|t| t.id) {
                        self.find_phantom_source(tab_id, sop_uid);
                    }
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
                    self.start_tab_extraction(tab_idx, request, ui.ctx());
                }
                TabAction::Query { tab_idx, request } => {
                    self.handle_query_request(tab_idx, request, ui.ctx());
                }
                TabAction::StartDelete { tab_idx, request } => {
                    self.start_tab_delete(tab_idx, request, ui.ctx());
                }
                TabAction::Selection { tab_idx, request } => {
                    self.handle_selection_request(tab_idx, request, ui.ctx());
                }
                TabAction::StartAnonymize { tab_idx, request } => {
                    self.start_tab_anonymize(tab_idx, request, ui.ctx());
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
                    self.deliver_deface_spec(tab_idx, target, *spec);
                }
                TabAction::DefaceNoFace {
                    tab_idx,
                    target,
                    for_uid,
                } => {
                    self.deliver_no_face(tab_idx, target, for_uid);
                }
                TabAction::AttributeEdit { tab_idx, request } => {
                    self.handle_attribute_edit_request(tab_idx, request);
                }
                TabAction::PatientOverviewTree { tab_idx, actions } => {
                    self.dispatch_patient_overview_tree(tab_idx, actions, ui);
                }
            }
        }
    }
}

/// The `TabAction` arms that do more than forward (plan-77 phase 2), grouped
/// by the tab kind that raises them. Each returns early where its arm used to
/// `continue`.
impl DicomBrowserApp {
    // ── Attribute tab: specialised views ──

    fn open_tab_registration(&mut self, tab_idx: usize) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let source = match &tab.content {
            TabContent::Attribute { diff_source, .. } => diff_source.clone(),
            _ => return,
        };

        match source {
            DiffSource::Remote { selection, .. } => {
                if let Some((pi, si, ri, ii)) = self.find_instance_indices_by_selection(&selection)
                {
                    self.open_remote_registration_view(pi, si, ri, ii);
                } else {
                    self.status =
                        "Could not resolve the selected registration instance.".to_owned();
                }
            }
            DiffSource::Local { sop_uid, .. } => {
                if let Some((pi, si, ri, ii)) = self.find_instance_indices_by_sop_uid(&sop_uid) {
                    self.open_remote_registration_view(pi, si, ri, ii);
                } else {
                    self.status = "View Registration needs the referenced image series loaded from a backend; it can't be shown from a standalone file.".to_owned();
                }
            }
        }
    }

    fn open_tab_structured_report(&mut self, tab_idx: usize) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let source = match &tab.content {
            TabContent::Attribute { diff_source, .. } => diff_source.clone(),
            _ => return,
        };

        match source {
            DiffSource::Remote { selection, .. } => {
                if let Some((pi, si, ri, ii)) = self.find_instance_indices_by_selection(&selection)
                {
                    self.open_remote_structured_report_view(pi, si, ri, ii);
                } else {
                    self.status =
                        "Could not resolve the selected structured report instance.".to_owned();
                }
            }
            DiffSource::Local { path, .. } => {
                self.open_local_structured_report_file(path);
            }
        }
    }

    fn open_tab_pdf_view(&mut self, tab_idx: usize) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let source = match &tab.content {
            TabContent::Attribute { diff_source, .. } => diff_source.clone(),
            _ => return,
        };
        let label = tab.label.clone();
        self.open_pdf_view(source, label);
    }

    fn open_tab_instance_attributes(&mut self, tab_idx: usize, ui: &mut egui::Ui) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let source = match &tab.content {
            TabContent::StructuredReport { diff_source, .. }
            | TabContent::EncapsulatedPdf { diff_source, .. } => diff_source.clone(),
            _ => return,
        };

        match source {
            DiffSource::Remote { selection, .. } => {
                if let Some((pi, si, ri, ii)) = self.find_instance_indices_by_selection(&selection)
                {
                    self.handle_tree_actions(
                        vec![TreeAction::ViewInstanceAttributes(pi, si, ri, ii)],
                        ui,
                    );
                } else {
                    self.status = "Could not resolve the selected instance in the tree.".to_owned();
                }
            }
            DiffSource::Local { path, .. } => {
                self.open_local_instance_attributes(path);
            }
        }
    }

    fn open_tab_mlc_leaves(&mut self, tab_idx: usize, beam_number: Option<i32>) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let source = match &tab.content {
            TabContent::Attribute { diff_source, .. } => diff_source.clone(),
            _ => return,
        };
        match source {
            DiffSource::Remote {
                selection: sel,
                backend,
                group,
            } => {
                self.open_mlc_viewer(backend, sel.instance, group, beam_number);
            }
            // Plans loaded from disk aren't in any backend — open the
            // file directly by path instead.
            DiffSource::Local {
                sop_uid,
                path,
                group,
                ..
            } => {
                self.open_local_mlc_viewer(sop_uid, path, group, beam_number);
            }
        }
        self.status = "Loading MLC leaves…".to_owned();
    }

    fn open_tab_dose_references(&mut self, tab_idx: usize) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let source = match &tab.content {
            TabContent::Attribute { diff_source, .. } => diff_source.clone(),
            _ => return,
        };
        match source {
            DiffSource::Remote {
                selection: sel,
                group,
                ..
            } => {
                if self.browser().backend.is_none() {
                    self.status = "No active backend".to_owned();
                    return;
                }
                self.open_dose_ref_viewer(sel.instance, group);
            }
            // Plans loaded from disk aren't in any backend — open the
            // file directly by path instead.
            DiffSource::Local {
                sop_uid,
                path,
                group,
                ..
            } => {
                self.open_local_dose_ref_viewer(sop_uid, path, group);
            }
        }
        self.status = "Loading dose references…".to_owned();
    }

    // ── Attribute tab: diff, move, download ──

    fn compare_tab_with_diff_base(&mut self, tab_idx: usize) {
        let Some(base) = self.diff_base.clone() else {
            self.status = "No diff file A selected yet.".to_owned();
            return;
        };
        let Some(right) = self.diff_source_for_tab(tab_idx) else {
            self.status = "The selected tab is not ready for diff yet.".to_owned();
            return;
        };
        self.open_diff_between(base, right);
    }

    fn compare_tab_with_open_tab(&mut self, current_idx: usize, other_idx: usize) {
        let Some(current) = self.diff_source_for_tab(current_idx) else {
            self.status = "The selected tab is not ready for diff yet.".to_owned();
            return;
        };
        let Some(other) = self.diff_source_for_tab(other_idx) else {
            self.status = "The selected open file is not ready for diff yet.".to_owned();
            return;
        };
        self.open_diff_between(other, current);
    }

    fn open_tab_trans_move(&mut self, tab_idx: usize, ctx: &egui::Context) {
        let Some(source) = self.diff_source_for_tab(tab_idx) else {
            self.status = "The selected tab is not ready for Trans-Move yet.".to_owned();
            warn!("[TAB] Trans-Move ignored: tab {tab_idx} not ready");
            return;
        };
        match source {
            DiffSource::Remote { selection, .. } => {
                debug!(
                    "[TAB] Trans-Move requested for remote instance: study={} series={} sop={}",
                    selection.instance.study_uid,
                    selection.instance.series_uid,
                    selection.instance.sop_uid,
                );
                if let Some(spec) = self.build_trans_move_spec_for_selection(&selection) {
                    let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref()
                    else {
                        self.status = "Trans-Move: no active source backend.".to_owned();
                        ctx.request_repaint();
                        return;
                    };
                    let first_addr = self
                        .address_bar
                        .history
                        .first()
                        .map(|c| c.address().to_owned());
                    self.status = format!("Opening Trans-Move for {}", selection.label);
                    if !self.trans_move_dialog.open_for(
                        spec,
                        crate::backend::trans_move::TransMoveSource::Backend(
                            std::sync::Arc::clone(backend),
                        ),
                        first_addr.as_deref(),
                    ) {
                        self.status = super::super::trans_move::TRANSFER_BUSY.to_owned();
                    }
                    ctx.request_repaint();
                } else {
                    self.status = format!(
                        "Could not resolve the tab instance for Trans-Move: {}",
                        selection.label,
                    );
                    warn!(
                        "[TAB] Trans-Move resolve failed: study={} series={} sop={}",
                        selection.instance.study_uid,
                        selection.instance.series_uid,
                        selection.instance.sop_uid,
                    );
                    ctx.request_repaint();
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
                        if !self
                            .trans_move_dialog
                            .open_for(spec, source, first_addr.as_deref())
                        {
                            self.status = super::super::trans_move::TRANSFER_BUSY.to_owned();
                        }
                        debug!("[TAB] Send requested for local file: {}", path.display(),);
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
                ctx.request_repaint();
            }
        }
    }

    // ── MPR tab ──

    fn open_mpr_loaded_instance(
        &mut self,
        tab_idx: usize,
        inst: crate::ui::mpr_viewer::LoadedInstanceRef,
    ) {
        if self.browser().backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        // File the new tab under the patient of the viewer the
        // "View" button was clicked in.
        let group = self
            .instance_tabs
            .get(tab_idx)
            .map(|t| t.group.clone())
            .unwrap_or_default();
        let already_open = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, super::super::types::TabContent::Attribute { sop_uid: u, .. } if *u == inst.instance.sop_uid)
        });
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }
        let diff_label = {
            let tail_start = inst.instance.sop_uid.len().saturating_sub(8);
            format!(
                "{} …{}",
                inst.modality,
                &inst.instance.sop_uid[tail_start..]
            )
        };
        let (tab_idx, tab_id) = self.push_tab(super::super::types::ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: group.clone(),
            label: inst.modality.clone(),
            detail: None,
            content: super::super::types::TabContent::Attribute {
                sop_uid: inst.instance.sop_uid.clone(),
                path: std::path::PathBuf::new(),
                diff_source: DiffSource::Remote {
                    selection: super::super::types::DiffSelection {
                        instance: inst.instance.clone(),
                        label: diff_label,
                    },
                    backend: std::sync::Arc::clone(self.browser().backend.as_ref().unwrap()),
                    group,
                },
                specialized_view: super::super::types::SpecializedViewAction::for_instance(
                    &inst.modality,
                    &inst.instance.sop_class_uid,
                ),
                viewer: Box::new(crate::ui::attribute_editor::AttributeEditorDialog::default()),
                loading: true,
                edit: self.edit_target_of(self.active_browser),
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;
        let backend = std::sync::Arc::clone(self.browser().backend.as_ref().unwrap());
        let edit_store = self.browser().edit_backend.clone();
        let series_desc = inst.modality.clone();
        spawn_task("instance-view", self.worker(), move || {
            let (result, raw) =
                crate::app::tree_actions::retrieve_for_view(&*backend, &inst.instance);
            let edit_path =
                crate::app::attr_edit::locate_for_edit(edit_store.as_ref(), &inst.instance);
            super::super::types::TaskResult::InstanceFileReady {
                series_desc,
                inst_num: String::new(),
                tab_id,
                result,
                edit_path,
                raw,
            }
        });
    }

    fn apply_rt_dose_selection(&mut self, tab_idx: usize, indices: Vec<usize>) {
        let Some(backend) = self.browser().backend.as_ref().map(std::sync::Arc::clone) else {
            self.status = "No active backend".to_owned();
            return;
        };
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let tab_id = tab.id;
        let TabContent::Mpr { viewer, .. } = &tab.content else {
            return;
        };
        let Some(sel) = viewer.rt_dose_selection.as_ref() else {
            return;
        };
        // Resolve indices → dose infos; pass along cached grids so
        // already-decoded doses are not fetched again.
        let selection: Vec<(usize, crate::model::RtDoseInfo)> = indices
            .iter()
            .filter_map(|&i| sel.available.get(i).map(|d| (i, d.clone())))
            .collect();
        if selection.is_empty() {
            return;
        }
        let cached: std::collections::HashMap<String, crate::model::DecodedDose> = selection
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
        spawn_stream("load_dose_selection", self.worker(), move |w| {
            super::super::dose_worker::load_dose_selection(
                backend,
                selection,
                cached,
                as_primary,
                placement,
                // The tab's image is already up.
                super::super::dose_worker::FirstImageGate::open(),
                tab_id,
                w,
            );
        });
        self.status = "Loading dose selection…".to_owned();
    }

    // ── Task tabs: extraction, delete, anonymize ──

    fn start_tab_extraction(
        &mut self,
        tab_idx: usize,
        request: crate::model::extract_data::ExtractionRequest,
        ctx: &egui::Context,
    ) {
        use crate::app::extract_data_worker::{parse_tag_string, run_extraction};
        use std::sync::Arc;

        let parsed_tags: Vec<Option<dicom_core::Tag>> = request
            .tags
            .iter()
            .map(|t| parse_tag_string(&t.tag))
            .collect();
        // The scope is UIDs and the backend the tab's own, both fixed when it
        // opened: no tree lookup, so a refresh or a browser-tab switch since
        // cannot redirect the extraction.
        let (tx, rx) = std::sync::mpsc::channel();
        let Some(super::super::types::TabContent::ExtractData { viewer, backend }) =
            self.instance_tabs.get_mut(tab_idx).map(|t| &mut t.content)
        else {
            return;
        };
        viewer.receive_results(rx);
        let backend = Arc::clone(backend);
        let scope = request.scope;
        let ctx_clone = ctx.clone();
        spawn_stream("extract-data", self.worker(), move |_| {
            run_extraction(backend, scope, parsed_tags, tx, ctx_clone);
        });
    }

    fn start_tab_delete(
        &mut self,
        tab_idx: usize,
        request: crate::ui::delete_tab::ConfirmedDelete,
        ctx: &egui::Context,
    ) {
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
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        viewer.receive_results(rx);
        let delete_backend = Arc::clone(backend);
        let browser_id = *browser_id;
        let instance_cache = self
            .browser_idx_by_id(browser_id)
            .and_then(|bi| self.tab_instance_cache(bi));
        let task_tx = self.task_tx.clone();
        let ctx_clone = ctx.clone();
        spawn_stream("delete", self.worker(), move |_| {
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

    fn start_tab_anonymize(
        &mut self,
        tab_idx: usize,
        request: Box<crate::ui::anonymize_tab::AnonymizeRequest>,
        ctx: &egui::Context,
    ) {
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
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        viewer.set_run_channel(rx, request.items.len());
        let backend = Arc::clone(backend);
        let browser_id = *browser_id;
        let task_tx = self.task_tx.clone();
        let ctx_clone = ctx.clone();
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
        spawn_stream("anonymize", self.worker(), move |_| {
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

    // ── Patient Overview tab ──

    fn dispatch_patient_overview_tree(
        &mut self,
        tab_idx: usize,
        actions: Vec<crate::ui::tree_view::TreeAction>,
        ui: &mut egui::Ui,
    ) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let TabContent::PatientOverview { browser_id, .. } = &tab.content else {
            return;
        };
        // Card actions carry tree indices (`pi`/`si`/`ri`) that only
        // resolve against the browser tab this overview was opened
        // from — every `TreeAction` handler implicitly addresses
        // `self.active_browser`, so bring that origin tab to the front first
        // (as clicking its row would; not persisted, it is a focus change).
        // Without it the positions mean nothing: drop them rather than act
        // on whichever tab happens to be active.
        let Some(bi) = self.browser_idx_by_id(*browser_id) else {
            self.status = "The browser tab this overview came from is closed.".to_owned();
            return;
        };
        self.focus_browser_tab(bi);
        self.handle_tree_actions(actions, ui);
    }
}
