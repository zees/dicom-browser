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

    /// Apply a change-feed report to the tabs on that connection (plan-41 §6.1).
    ///
    /// Two signals with distinct meanings: a marker on a patient row says *this
    /// patient* has data the tree does not show; the tab badge says something is
    /// new that cannot be pointed at from here — an unloaded patient, or a feed
    /// that lost entries and can no longer make a per-patient claim.
    pub(super) fn on_changes_polled(
        &mut self,
        browser_ids: &[u64],
        scopes: &[crate::backend::watch::ChangedScope],
        truncated: bool,
    ) {
        let mut marked = 0usize;
        for id in browser_ids {
            let Some(bi) = self.browser_idx_by_id(*id) else {
                continue;
            };
            marked += apply_change_report(&mut self.browser_tabs[bi], scopes, truncated);
        }

        if truncated {
            self.status = "Server change feed fell behind — press ⟳ to reload.".to_owned();
        } else if marked > 0 {
            self.status = "New data on the server.".to_owned();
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

/// Apply one change-feed report to a single tab. Returns how many patients this
/// newly marked.
///
/// Split out of `on_changes_polled` so the branch table in plan-41 §6.1 can be
/// tested against a bare `BrowserTab`, without standing up an app.
fn apply_change_report(
    tab: &mut crate::app::browser_tab::BrowserTab,
    scopes: &[crate::backend::watch::ChangedScope],
    truncated: bool,
) -> usize {
    if truncated {
        // Entries were lost, so "these things changed" is no longer a complete
        // statement. Keeping the marks would imply everything unmarked is
        // current, which is precisely what is no longer established.
        tab.changed_patients.clear();
        tab.changed_studies.clear();
        tab.changed_series.clear();
        tab.folder_changed = true;
        return 0;
    }

    let mut marked = 0usize;
    for scope in scopes {
        let Some(patient) = tab
            .patients
            .iter()
            .find(|p| p.patient_id == scope.patient_id)
        else {
            // Nothing in this tree to point at: a patient the tab has not
            // loaded, or one that did not exist at the last query.
            tab.folder_changed = true;
            continue;
        };

        // Mark the deepest coordinate that actually has a row, and every
        // ancestor above it. Marking only the deepest would hide the signal
        // whenever the user collapses the patient; marking the chain traces the
        // path down to what moved, the way a file tree propagates a modified
        // marker to parent folders.
        let mut deepest_marked_new = false;

        if let Some(study_uid) = &scope.study_instance_uid {
            let study = patient
                .studies
                .iter()
                .find(|s| &s.study_instance_uid == study_uid);
            match study {
                Some(study) => {
                    // A series that just arrived has no row yet — series are
                    // loaded lazily — so the study is the deepest truthful mark.
                    let series_present = scope.series_instance_uid.as_ref().is_some_and(|uid| {
                        study.series.iter().any(|se| &se.series_instance_uid == uid)
                    });
                    if series_present {
                        let uid = scope.series_instance_uid.clone().unwrap_or_default();
                        deepest_marked_new |= tab.changed_series.insert(uid);
                    }
                    deepest_marked_new |= tab.changed_studies.insert(study_uid.clone());
                }
                None => {
                    // The study itself is new or not loaded; the patient row is
                    // as deep as this tree can point.
                    tab.folder_changed = true;
                }
            }
        }

        deepest_marked_new |= tab.changed_patients.insert(scope.patient_id.clone());
        if deepest_marked_new {
            marked += 1;
        }
    }
    marked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::browser_tab::BrowserTab;
    use crate::backend::watch::ChangedScope;
    use crate::backend::{DicomAttribute, LoadState, Patient, Series, Study};

    fn series(uid: &str) -> Series {
        Series {
            series_instance_uid: uid.to_owned(),
            series_number: String::new(),
            series_description: String::new(),
            modality: String::new(),
            series_date: String::new(),
            series_time: String::new(),
            number_of_series_related_instances: None,
            instances: Vec::new(),
            attributes: Vec::new(),
            load_state: LoadState::NotLoaded,
        }
    }

    fn study(uid: &str, series_uids: &[&str]) -> Study {
        Study {
            study_instance_uid: uid.to_owned(),
            study_date: String::new(),
            study_description: String::new(),
            accession_number: String::new(),
            series: series_uids.iter().map(|u| series(u)).collect(),
            attributes: Vec::new(),
            load_state: LoadState::NotLoaded,
        }
    }

    fn patient_with(id: &str, studies: Vec<Study>) -> Patient {
        Patient {
            patient_id: id.to_owned(),
            patient_name: format!("Name^{id}"),
            birth_date: String::new(),
            sex: String::new(),
            studies,
            attributes: vec![DicomAttribute::new("(0010,0020)", "PatientID", id)],
        }
    }

    fn patient(id: &str) -> Patient {
        patient_with(id, Vec::new())
    }

    fn tab_with(patients: Vec<Patient>) -> BrowserTab {
        let mut tab = BrowserTab::new(1);
        tab.patients = patients;
        tab
    }

    fn scope(patient: &str, study: Option<&str>, series: Option<&str>) -> ChangedScope {
        ChangedScope {
            patient_id: patient.to_owned(),
            study_instance_uid: study.map(str::to_owned),
            series_instance_uid: series.map(str::to_owned),
        }
    }

    // ── Patient-level feed (a gateway without `level=series`) ─────────────

    #[test]
    fn a_loaded_patient_is_marked_and_the_badge_stays_off() {
        let mut tab = tab_with(vec![patient("P1"), patient("P2")]);
        let marked = apply_change_report(&mut tab, &[ChangedScope::patient("P1")], false);
        assert_eq!(marked, 1);
        assert!(tab.changed_patients.contains("P1"));
        assert!(!tab.changed_patients.contains("P2"));
        assert!(
            !tab.folder_changed,
            "a patient that could be marked must not also raise the tab badge"
        );
    }

    #[test]
    fn an_unknown_patient_raises_the_badge_instead() {
        // There is no row to mark, so the coarse signal is the honest one.
        let mut tab = tab_with(vec![patient("P1")]);
        let marked = apply_change_report(&mut tab, &[ChangedScope::patient("P9")], false);
        assert_eq!(marked, 0);
        assert!(tab.changed_patients.is_empty());
        assert!(tab.folder_changed);
    }

    #[test]
    fn marking_the_same_patient_twice_counts_once() {
        let mut tab = tab_with(vec![patient("P1")]);
        let one = [ChangedScope::patient("P1")];
        assert_eq!(apply_change_report(&mut tab, &one, false), 1);
        assert_eq!(
            apply_change_report(&mut tab, &one, false),
            0,
            "a repeat report must not re-announce an already-marked patient"
        );
        assert_eq!(tab.changed_patients.len(), 1);
    }

    #[test]
    fn truncated_clears_every_mark_and_raises_the_badge() {
        // Entries were lost: the marks that survive would falsely imply
        // everything else is current.
        let mut tab = tab_with(vec![patient_with("P1", vec![study("S1", &["R1"])])]);
        apply_change_report(&mut tab, &[scope("P1", Some("S1"), Some("R1"))], false);
        assert!(!tab.changed_series.is_empty());

        let marked = apply_change_report(&mut tab, &[ChangedScope::patient("P1")], true);
        assert_eq!(marked, 0);
        assert!(tab.changed_patients.is_empty());
        assert!(tab.changed_studies.is_empty());
        assert!(
            tab.changed_series.is_empty(),
            "a truncated feed must not leave stale per-scope claims"
        );
        assert!(tab.folder_changed);
    }

    #[test]
    fn marks_are_keyed_by_identity_so_they_survive_a_reordered_tree() {
        // The poller knows nothing about tree positions; `search_marks` is
        // positional and has to be cleared on every structural change, and this
        // is the property that lets these marks avoid that.
        let mut tab = tab_with(vec![
            patient_with("P1", vec![study("S1", &["R1"])]),
            patient_with("P2", vec![study("S2", &["R2"])]),
        ]);
        apply_change_report(&mut tab, &[scope("P2", Some("S2"), Some("R2"))], false);

        tab.patients.reverse();
        tab.patients.insert(0, patient("P0"));

        assert!(tab.changed_patients.contains("P2"));
        assert!(tab.changed_studies.contains("S2"));
        assert!(tab.changed_series.contains("R2"));
    }

    // ── Series-level feed: the escalation ladder ──────────────────────────

    #[test]
    fn a_loaded_series_marks_the_whole_ancestor_chain() {
        // Marking only the deepest node would hide the signal the moment the
        // user collapses the patient.
        let mut tab = tab_with(vec![patient_with("P1", vec![study("S1", &["R1"])])]);
        let marked = apply_change_report(&mut tab, &[scope("P1", Some("S1"), Some("R1"))], false);
        assert_eq!(marked, 1);
        assert!(tab.changed_series.contains("R1"));
        assert!(tab.changed_studies.contains("S1"));
        assert!(tab.changed_patients.contains("P1"));
        assert!(!tab.folder_changed);
    }

    #[test]
    fn a_series_not_yet_in_the_tree_marks_the_study() {
        // The common case for "a new series arrived": series are loaded lazily,
        // so the series that just appeared has no row. The study is the deepest
        // truthful mark — and claiming the series would point at nothing.
        let mut tab = tab_with(vec![patient_with("P1", vec![study("S1", &["R1"])])]);
        let marked = apply_change_report(&mut tab, &[scope("P1", Some("S1"), Some("R_NEW"))], false);
        assert_eq!(marked, 1);
        assert!(
            tab.changed_series.is_empty(),
            "a series with no row must not be marked"
        );
        assert!(tab.changed_studies.contains("S1"));
        assert!(tab.changed_patients.contains("P1"));
        assert!(
            !tab.folder_changed,
            "the study could be marked, so the coarse badge is not needed"
        );
    }

    #[test]
    fn a_study_not_yet_in_the_tree_marks_the_patient_and_raises_the_badge() {
        let mut tab = tab_with(vec![patient_with("P1", vec![study("S1", &["R1"])])]);
        let marked = apply_change_report(&mut tab, &[scope("P1", Some("S_NEW"), None)], false);
        assert_eq!(marked, 1);
        assert!(tab.changed_studies.is_empty());
        assert!(tab.changed_patients.contains("P1"));
        assert!(
            tab.folder_changed,
            "a study with no row is something the tree cannot point at"
        );
    }

    #[test]
    fn an_unloaded_study_does_not_get_a_series_mark_from_another_study() {
        // Series UIDs are globally unique, but the lookup must still be scoped
        // to the study the feed named — otherwise a same-named row elsewhere
        // could satisfy it.
        let mut tab = tab_with(vec![patient_with(
            "P1",
            vec![study("S1", &["R1"]), study("S2", &["R2"])],
        )]);
        apply_change_report(&mut tab, &[scope("P1", Some("S1"), Some("R2"))], false);
        assert!(
            tab.changed_series.is_empty(),
            "R2 does not belong to S1, so nothing under S1 may be marked as R2"
        );
        assert!(tab.changed_studies.contains("S1"));
    }
}
