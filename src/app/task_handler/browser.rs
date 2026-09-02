use dicom_object::DefaultDicomObject;

use crate::backend::{BackendError, Instance, Patient, Series};

use super::super::DicomBrowserApp;
use super::super::instance_title::instance_title;
use super::super::types::{BrowseHint, FolderUpdate, PatientTag, TabContent, TabGroup};

fn patient_sort_key(value: &str) -> String {
    value.trim().to_lowercase()
}

impl DicomBrowserApp {
    /// Status-line prefix identifying which browser tab a message belongs to.
    /// Empty for the active tab; `"[name] "` for background tabs, since several
    /// tabs can load concurrently.
    fn tab_status_prefix(&self, bi: usize) -> String {
        if bi == self.active_browser {
            String::new()
        } else {
            format!("[{}] ", self.browser_tabs[bi].label())
        }
    }

    pub(super) fn on_external_open_paths(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        focus: bool,
        ui: &mut egui::Ui,
    ) {
        self.process_local_paths(paths);
        if focus {
            self.request_foreground(ui.ctx());
        }
    }

    pub(super) fn on_patients_load_progress(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        processed: usize,
        total: usize,
        parsed: usize,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation
            || !self.browser_tabs[bi].loading_patients
        {
            return; // late progress from a cancelled/timed-out scan
        }
        self.browser_tabs[bi].patients_load_progress = Some((processed, total, parsed));
        // `total == 0` is the filesystem scan's enumeration phase, where the file
        // count is not yet known — report the running tally instead of a ratio.
        self.status = if total > 0 {
            format!(
                "{}Scanning filesystem... {processed}/{total} files (parsed {parsed})",
                self.tab_status_prefix(bi)
            )
        } else {
            format!(
                "{}Listing files... {processed} found",
                self.tab_status_prefix(bi)
            )
        };
    }

    /// A watched folder finished reconciling — apply the change to the tree in
    /// place (plan-35 §4.3).
    ///
    /// Not a reload: re-querying would discard every lazily-loaded series and
    /// would force the positional view state to be re-keyed, because
    /// `on_patients_loaded` rebuilds and sorts. Mutating avoids both, and the
    /// node content in `update` came from the same queries a reload would have
    /// used, so nothing here reconstructs a node by hand.
    pub(super) fn on_folder_synced(&mut self, browser_ids: &[u64], update: FolderUpdate) {
        if update.failed {
            // The index is up to date but the tree could not be, so tell the
            // user rather than showing something stale as if it were fresh.
            self.flag_folders_changed(browser_ids);
            return;
        }
        if update.touched_studies.is_empty() {
            return; // the events turned out to be nothing
        }

        let mut any_structural = false;
        for id in browser_ids {
            let Some(bi) = self.browser_idx_by_id(*id) else {
                continue;
            };
            // A query is rebuilding this tab wholesale; its result is fresher
            // than this delta, so let it win rather than racing it.
            if self.browser_tabs[bi].loading_patients {
                self.browser_tabs[bi].folder_changed = true;
                continue;
            }

            let tab = &mut self.browser_tabs[bi];
            let mut cursor = crate::app::tree_update::TreeCursor {
                patients: &mut tab.patients,
                state: &mut tab.tree_state,
                selection: &mut tab.selection,
            };
            let outcome = crate::app::tree_update::apply_study_refresh(
                &mut cursor,
                &update.touched_studies,
                update.fresh.clone(),
            );
            for (patient_id, study_uid, series) in &update.series {
                crate::app::tree_update::apply_series_refresh(
                    &mut cursor,
                    patient_id,
                    study_uid,
                    series.clone(),
                );
            }

            if outcome.structural {
                any_structural = true;
                // Search marks are positional indices into the patient tree and
                // have no identity to re-key by; recomputing them is the
                // search's job, not the watcher's.
                tab.search_marks.clear();
            }
            if outcome.needs_refresh {
                tab.folder_changed = true;
            }
        }

        if any_structural {
            self.status = "Folder updated.".to_owned();
        }
    }

    /// Fall back to the "folder changed" badge for these tabs.
    fn flag_folders_changed(&mut self, browser_ids: &[u64]) {
        for id in browser_ids {
            if let Some(bi) = self.browser_idx_by_id(*id) {
                self.browser_tabs[bi].folder_changed = true;
            }
        }
        self.status = "Folder changed on disk — press ⟳ to reload.".to_owned();
    }

    pub(super) fn on_patients_loaded(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        result: Result<Vec<Patient>, BackendError>,
        ui: &mut egui::Ui,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation {
            // Superseded or already timed out — discard.
            return;
        }
        self.browser_tabs[bi].loading_patients = false;
        self.browser_tabs[bi].patients_load_progress = None;
        self.browser_tabs[bi].query_checkin = None;
        self.browser_tabs[bi].query_cancel = None;
        self.browser_tabs[bi].browse_hint = BrowseHint::None;
        match result {
            Ok(mut patients) => {
                patients.sort_by(|left, right| {
                    patient_sort_key(&left.patient_name)
                        .cmp(&patient_sort_key(&right.patient_name))
                        .then_with(|| {
                            patient_sort_key(&left.patient_id)
                                .cmp(&patient_sort_key(&right.patient_id))
                        })
                });
                let tab = &mut self.browser_tabs[bi];
                tab.patients = patients;
                tab.tree_state = crate::ui::tree_view::TreeViewState::from_patients(&tab.patients);
                tab.selection = crate::ui::tree_view::TreeSelection::default();
                self.status = format!(
                    "Connected: {}  ({} patients)",
                    self.browser_tabs[bi].address,
                    self.browser_tabs[bi].patients.len()
                );
                self.try_progress_pending_navigation(bi, ui.ctx());
                // A `.dwz` restore waits here: its viewer tabs can only be
                // opened once the extracted archive has been indexed.
                self.try_finish_bundle_restore(browser_id, ui.ctx());
            }
            Err(e) => {
                let msg = e.to_string();
                if bi != self.active_browser || !self.try_open_tls_prompt_for_current_error(&msg) {
                    self.status = format!("Error: {e}");
                }
                self.browser_tabs[bi].pending_navigation = None;
                // A `.dwz` waiting on this scan will never get its index, so
                // drop it rather than leaving the restore pending forever.
                self.abandon_bundle_restore(browser_id, &msg);
            }
        }
    }

    pub(super) fn on_availability_checked(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        result: Result<String, String>,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation {
            return; // superseded by a newer connect/query
        }
        self.browser_tabs[bi].loading_patients = false;
        self.browser_tabs[bi].patients_load_progress = None;
        match result {
            Ok(msg) => {
                self.browser_tabs[bi].browse_hint = BrowseHint::Available(msg);
                self.status = format!("Connected (not queried): {}", self.browser_tabs[bi].address);
            }
            Err(e) => {
                self.browser_tabs[bi].browse_hint = BrowseHint::None;
                if bi != self.active_browser || !self.try_open_tls_prompt_for_current_error(&e) {
                    self.status = format!("Connection check failed: {e}");
                }
            }
        }
    }

    pub(super) fn on_series_stream_item(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        pi: usize,
        si: usize,
        series: Series,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation {
            return; // tree was rebuilt since this stream started
        }
        let tab = &mut self.browser_tabs[bi];
        tab.patients[pi].studies[si].series.push(series);
        tab.tree_state.series_open[pi][si].push(false);
        let loaded = tab.patients[pi].studies[si].series.len();
        self.status = format!("{}Loading series... ({loaded})", self.tab_status_prefix(bi));
    }

    pub(super) fn on_series_stream_done(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        pi: usize,
        si: usize,
        result: Result<(), BackendError>,
        ui: &mut egui::Ui,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation {
            return; // tree was rebuilt since this stream started
        }
        match result {
            Ok(()) => {
                let n = self.browser_tabs[bi].patients[pi].studies[si].series.len();
                self.browser_tabs[bi].patients[pi].studies[si].load_state =
                    crate::backend::LoadState::Loaded;
                self.status = format!("{}Loaded {n} series", self.tab_status_prefix(bi));
                self.try_progress_pending_navigation(bi, ui.ctx());
            }
            Err(e) => {
                self.browser_tabs[bi].patients[pi].studies[si].load_state =
                    crate::backend::LoadState::Error(e.to_string());
                let msg = e.to_string();
                if bi != self.active_browser || !self.try_open_tls_prompt_for_current_error(&msg) {
                    self.status =
                        format!("{}Error loading series: {e}", self.tab_status_prefix(bi));
                }
                self.browser_tabs[bi].pending_navigation = None;
            }
        }
        // A running search may have requested this series list
        // (study was unexpanded when the search started); let it
        // continue with the study's instance queries.
        self.on_search_series_loaded(bi, pi, si, ui.ctx());
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_instances_loaded(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        pi: usize,
        si: usize,
        ri: usize,
        search_gen: Option<u64>,
        result: Result<Vec<Instance>, BackendError>,
        ui: &mut egui::Ui,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation {
            return; // tree was rebuilt since this query started
        }
        match result {
            Ok(mut instances) => {
                let n = instances.len();
                let series = &mut self.browser_tabs[bi].patients[pi].studies[si].series[ri];
                crate::backend::sort_instances(&mut instances, &series.modality);
                series.instances = instances;
                series.load_state = crate::backend::LoadState::Loaded;
                if search_gen.is_none() {
                    self.status = format!("{}Loaded {n} instances", self.tab_status_prefix(bi));
                    self.try_progress_pending_navigation(bi, ui.ctx());
                }
                if let Some(generation) = search_gen
                    && generation == self.browser_tabs[bi].search.generation
                    && self.browser_tabs[bi].search.running
                {
                    let tab = &mut self.browser_tabs[bi];
                    tab.search.pending = tab.search.pending.saturating_sub(1);
                    if tab.search.pending == 0 && tab.search.pending_series == 0 {
                        tab.search.running = false;
                        self.finalize_search(bi);
                        if let Some(queued_text) = self.browser_tabs[bi].search.queued.take() {
                            self.browser_tabs[bi].search.text = queued_text;
                            self.start_search_queries(bi, ui.ctx());
                        }
                    }
                }
            }
            Err(e) => {
                if let Some(generation) = search_gen {
                    // C-FIND error during search — decrement pending and continue
                    if generation == self.browser_tabs[bi].search.generation
                        && self.browser_tabs[bi].search.running
                    {
                        let tab = &mut self.browser_tabs[bi];
                        tab.search.pending = tab.search.pending.saturating_sub(1);
                        if tab.search.pending == 0 && tab.search.pending_series == 0 {
                            tab.search.running = false;
                            self.finalize_search(bi);
                            if let Some(queued_text) = self.browser_tabs[bi].search.queued.take() {
                                self.browser_tabs[bi].search.text = queued_text;
                                self.start_search_queries(bi, ui.ctx());
                            }
                        }
                    }
                } else {
                    self.browser_tabs[bi].patients[pi].studies[si].series[ri].load_state =
                        crate::backend::LoadState::Error(e.to_string());
                    let msg = e.to_string();
                    if bi != self.active_browser
                        || !self.try_open_tls_prompt_for_current_error(&msg)
                    {
                        self.status =
                            format!("{}Error loading instances: {e}", self.tab_status_prefix(bi));
                    }
                    self.browser_tabs[bi].pending_navigation = None;
                }
            }
        }
    }

    pub(super) fn on_instance_file_ready(
        &mut self,
        tab_idx: usize,
        series_desc: String,
        inst_num: String,
        result: Result<DefaultDicomObject, BackendError>,
    ) {
        match result {
            Ok(obj) => {
                if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                    // The tab was opened with the modality as a placeholder label,
                    // since only the retrieved object carries the attributes that
                    // actually identify it.
                    let title = instance_title(&obj);
                    // A tab opened before its patient was known (deep link,
                    // restored workspace) is filed now that the object is here.
                    if matches!(tab.group, TabGroup::Unresolved) {
                        tab.group = TabGroup::of(PatientTag::from_object(&obj));
                    }
                    let retitle = match &mut tab.content {
                        TabContent::Attribute {
                            viewer, loading, ..
                        } => {
                            viewer.view_object(obj);
                            *loading = false;
                            true
                        }
                        TabContent::StructuredReport {
                            viewer, loading, ..
                        } => {
                            viewer.parse_object(&obj);
                            *loading = false;
                            true
                        }
                        _ => false,
                    };
                    if retitle {
                        tab.label = title.label;
                        tab.detail = title.detail;
                    }
                }
                self.status = format!(
                    "Opened full instance: {} | Instance #{}",
                    series_desc, inst_num
                );
            }
            Err(e) => {
                if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                    match &mut tab.content {
                        TabContent::Attribute { loading, .. }
                        | TabContent::StructuredReport { loading, .. } => {
                            *loading = false;
                        }
                        _ => {}
                    }
                    tab.label = "!".to_owned();
                }
                self.status = format!("Could not retrieve instance object: {e}");
            }
        }
    }
}
