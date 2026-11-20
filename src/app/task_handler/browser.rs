use dicom_object::DefaultDicomObject;

use crate::archive_tree_cache::SnapshotOrigin;
use crate::backend::{BackendError, Instance, Patient, Series};

use super::super::DicomBrowserApp;
use super::super::instance_title::instance_title;
use super::super::tab_ids::tab_mut;
use super::super::tree_update::StudyKey;
use super::super::types::{
    BrowseHint, FolderUpdate, PatientTag, TabContent, TabGroup, TabId, TaskResult,
};

fn patient_sort_key(value: &str) -> String {
    value.trim().to_lowercase()
}

/// What the status line says after a study's series list arrives.
///
/// A count of zero is a real answer and gets a sentence of its own: with
/// plan-46 the row may come from a stored tree and name a study the archive no
/// longer has, and "Loaded 0 series" reads like a successful load of nothing
/// (plan-46 §9.1). The tree row says the same thing in place
/// (`EMPTY_STUDY_NOTE`); this is the half the user sees without looking down.
fn series_load_report(n: usize) -> String {
    if n == 0 {
        "This study has no series — it may have been removed from the archive.".to_owned()
    } else {
        format!("Loaded {n} series")
    }
}

impl DicomBrowserApp {
    /// Status-line prefix identifying which browser tab a message belongs to.
    /// Empty for the active tab; `"[name] "` for background tabs, since several
    /// tabs can load concurrently.
    pub(super) fn tab_status_prefix(&self, bi: usize) -> String {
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
        ctx: &egui::Context,
    ) {
        let mut marked = 0usize;
        for id in browser_ids {
            let Some(bi) = self.browser_idx_by_id(*id) else {
                continue;
            };
            // Before the marks move: a patient-wide scope is resolved to the
            // studies the tree shows for it.
            let changed = changed_studies(&self.browser_tabs[bi], scopes);
            self.forget_cached_studies(bi, changed);
            marked += apply_change_report(&mut self.browser_tabs[bi], scopes, truncated);
        }

        // A study whose series are already on screen has a stale series list the
        // moment a series is added to it — the mark alone would point at a node
        // whose children are out of date.
        if !truncated {
            // Runs first: a patient it takes on is re-read whole, so the
            // per-study refresh below must not query the same series again.
            self.reload_marked_visible_patients(browser_ids, scopes, ctx);
            self.refresh_loaded_series_for_changes(browser_ids, scopes, ctx);
            self.discover_new_patients(browser_ids, scopes, ctx);
        }

        // An open Patient Overview is a second view of the same data and is not
        // reached by the tree marks (plan-43).
        self.refresh_overviews_for_changes(browser_ids, scopes, truncated, ctx);

        if truncated {
            self.status = "Server change feed fell behind — press ⟳ to reload.".to_owned();
        } else if marked > 0 {
            self.status = "New data on the server.".to_owned();
        }
    }

    /// Re-run any Patient Overview that asked for a rebuild, now that this
    /// tab's tree is current (plan-43 §6).
    pub(super) fn try_finish_overview_reload(&mut self, bi: usize, ctx: &egui::Context) {
        if !std::mem::take(&mut self.browser_tabs[bi].pending_overview_reload) {
            return;
        }
        let browser_id = self.browser_tabs[bi].id;
        let patients: Vec<String> = self
            .instance_tabs
            .iter()
            .filter_map(|tab| match &tab.content {
                TabContent::PatientOverview {
                    viewer,
                    browser_id: owner,
                    ..
                } if *owner == browser_id => Some(viewer.patient_id.clone()),
                _ => None,
            })
            .collect();
        if patients.is_empty() {
            return;
        }
        // `start_patient_overview` resolves its patient against the *active*
        // browser tab, the same assumption every card action makes, so point it
        // at the tab whose overview asked.
        self.active_browser = bi;
        for patient_id in patients {
            let Some(pi) = self.browser_tabs[bi]
                .patients
                .iter()
                .position(|p| p.patient_id == patient_id)
            else {
                // The patient is gone from the archive; leave the tab as it is
                // rather than emptying it behind the user's back.
                continue;
            };
            self.start_patient_overview(pi, ctx);
        }
    }

    /// Let the feed drive the patient reload for what the user is actually
    /// looking at (plan-47 §4.8).
    ///
    /// The manual action is the feature; this is a convenience built on it, and
    /// two bounds keep a busy archive from turning into a query storm: only
    /// patients whose node is **expanded**, and at most [`MAX_FEED_RELOADS`]
    /// per report. Everything else stays marked and waits for the user.
    fn reload_marked_visible_patients(
        &mut self,
        browser_ids: &[u64],
        scopes: &[crate::backend::watch::ChangedScope],
        ctx: &egui::Context,
    ) {
        /// How many patients one change report may re-query on its own.
        const MAX_FEED_RELOADS: usize = 8;

        for id in browser_ids {
            let Some(bi) = self.browser_idx_by_id(*id) else {
                continue;
            };
            let mut wanted: Vec<usize> = Vec::new();
            for scope in scopes {
                if wanted.len() >= MAX_FEED_RELOADS {
                    break;
                }
                let tab = &self.browser_tabs[bi];
                let Some(pi) = tab
                    .patients
                    .iter()
                    .position(|p| p.patient_id == scope.patient_id)
                else {
                    continue; // `discover_new_patients` answers for those
                };
                if !tab
                    .tree_state
                    .patients_open
                    .get(pi)
                    .copied()
                    .unwrap_or(false)
                {
                    continue; // collapsed: the mark is signal enough
                }
                if crate::ui::tree_view::reload_blocked(
                    &scope.patient_id,
                    tab.loading_patients,
                    &tab.reloading_patients,
                )
                .is_some()
                    || wanted.contains(&pi)
                {
                    continue;
                }
                wanted.push(pi);
            }
            // Nothing above mutates the tree, so these positions are still the
            // ones just resolved; `start_patient_reload` converts them to IDs.
            for pi in wanted {
                self.start_patient_reload(bi, pi, ctx);
            }
        }
    }

    /// Re-query the series of changed studies that are **already loaded** in the
    /// tree, so a newly arrived series actually appears under its study.
    ///
    /// Unloaded studies are skipped: their series are fetched on expand, and
    /// `apply_series_refresh` is a no-op for them anyway. The mark on the study
    /// is what tells the user there is something there to expand.
    fn refresh_loaded_series_for_changes(
        &mut self,
        browser_ids: &[u64],
        scopes: &[crate::backend::watch::ChangedScope],
        ctx: &egui::Context,
    ) {
        for id in browser_ids {
            let Some(bi) = self.browser_idx_by_id(*id) else {
                continue;
            };
            let Some(backend) = self.browser_tabs[bi].backend.clone() else {
                continue;
            };

            // Only studies this tree has expanded, de-duplicated: one poll can
            // name several series of the same study.
            let mut wanted: Vec<(String, String)> = Vec::new();
            for scope in scopes {
                let Some(study_uid) = &scope.study_instance_uid else {
                    continue;
                };
                let loaded = self.browser_tabs[bi].patients.iter().any(|p| {
                    p.patient_id == scope.patient_id
                        && p.studies.iter().any(|s| {
                            &s.study_instance_uid == study_uid
                                && s.load_state == crate::backend::LoadState::Loaded
                        })
                });
                if self.browser_tabs[bi]
                    .reloading_patients
                    .contains(&scope.patient_id)
                {
                    continue; // a scoped reload is already re-reading this one
                }
                let entry = (scope.patient_id.clone(), study_uid.clone());
                if loaded && !wanted.contains(&entry) {
                    wanted.push(entry);
                }
            }
            if wanted.is_empty() {
                continue;
            }

            let tx = self.task_tx.clone();
            let ctx = ctx.clone();
            let browser_ids = vec![*id];
            std::thread::spawn(move || {
                let entries: Vec<(String, String, Vec<crate::backend::Series>)> = wanted
                    .into_iter()
                    .filter_map(|(patient_id, study_uid)| {
                        match backend.query_series(&study_uid) {
                            Ok(series) => Some((patient_id, study_uid, series)),
                            Err(e) => {
                                // The study keeps the series list it has, which
                                // is the last thing known to be true about it.
                                log::warn!(
                                    "change feed: re-query of study {study_uid} failed: {e}"
                                );
                                None
                            }
                        }
                    })
                    .collect();
                if entries.is_empty() {
                    return;
                }
                let _ = tx.send(TaskResult::TreeSeriesRefreshed {
                    browser_ids,
                    entries,
                });
                ctx.request_repaint();
            });
        }
    }

    /// Apply refreshed series lists to the tree (plan-43).
    pub(super) fn on_tree_series_refreshed(
        &mut self,
        browser_ids: &[u64],
        entries: Vec<(String, String, Vec<crate::backend::Series>)>,
    ) {
        for id in browser_ids {
            let Some(bi) = self.browser_idx_by_id(*id) else {
                continue;
            };
            // A query is rebuilding this tab wholesale; its result is fresher
            // than this refresh, so let it win rather than racing it.
            if self.browser_tabs[bi].loading_patients {
                continue;
            }
            let tab = &mut self.browser_tabs[bi];
            let mut cursor = crate::app::tree_update::TreeCursor {
                patients: &mut tab.patients,
                state: &mut tab.tree_state,
                selection: &mut tab.selection,
            };
            for (patient_id, study_uid, series) in &entries {
                crate::app::tree_update::apply_series_refresh(
                    &mut cursor,
                    patient_id,
                    study_uid,
                    series.clone(),
                );
            }
        }
    }

    /// Query patients the feed named that this tree does not have, and add them.
    ///
    /// The tree can be a *filtered* view — the active tab's query carries the
    /// address bar's search term — so the patient is fetched with that same
    /// filter applied. Letting the archive decide whether the patient belongs
    /// here is what keeps the tree equal to what a reload would produce; testing
    /// the name against the filter locally would be a second implementation of
    /// the archive's own matching, free to disagree with it.
    fn discover_new_patients(
        &mut self,
        browser_ids: &[u64],
        scopes: &[crate::backend::watch::ChangedScope],
        ctx: &egui::Context,
    ) {
        for id in browser_ids {
            let Some(bi) = self.browser_idx_by_id(*id) else {
                continue;
            };
            if self.browser_tabs[bi].loading_patients {
                continue; // a query is already rebuilding this tab
            }
            let Some(backend) = self.browser_tabs[bi].backend.clone() else {
                continue;
            };

            // Unknown patients, with the studies the feed named for them.
            let mut unknown: Vec<(String, Vec<String>)> = Vec::new();
            for scope in scopes {
                if scope.patient_id.trim().is_empty() {
                    continue; // an instance stored without a PatientID
                }
                if self.browser_tabs[bi]
                    .patients
                    .iter()
                    .any(|p| p.patient_id == scope.patient_id)
                {
                    continue;
                }
                let study = scope.study_instance_uid.clone();
                match unknown.iter_mut().find(|(pid, _)| pid == &scope.patient_id) {
                    Some((_, studies)) => {
                        if let Some(uid) = study
                            && !studies.contains(&uid)
                        {
                            studies.push(uid);
                        }
                    }
                    None => unknown.push((scope.patient_id.clone(), study.into_iter().collect())),
                }
            }
            if unknown.is_empty() {
                continue;
            }

            // The same filter this tab's own query would use: the address bar's
            // search applies to the active tab only, exactly as in
            // `refresh_tab_from_backend`.
            let search_value = if bi == self.active_browser {
                self.address_bar.search_value().map(|v| {
                    if v.starts_with('*') && v.ends_with('*') {
                        v
                    } else {
                        format!("*{}*", v.trim_matches('*'))
                    }
                })
            } else {
                None
            };

            let tx = self.task_tx.clone();
            let ctx = ctx.clone();
            let browser_ids = vec![*id];
            std::thread::spawn(move || {
                let mut fresh: Vec<crate::backend::Patient> = Vec::new();
                let mut touched_studies: Vec<String> = Vec::new();
                // Patients the archive did not place in this view: they do not
                // match the tab's filter, or the query failed. Either way the
                // tree cannot show them and the badge is the honest signal.
                let mut missing: Vec<String> = Vec::new();
                for (patient_id, studies) in unknown {
                    let query = crate::backend::StudyQuery {
                        patient_id: Some(patient_id.clone()),
                        patient_name: search_value.clone(),
                        ..crate::backend::StudyQuery::default()
                    };
                    match backend.query_studies(&query) {
                        Ok(found) => {
                            if found.is_empty() {
                                missing.push(patient_id.clone());
                            }
                            for patient in &found {
                                for study in &patient.studies {
                                    if !touched_studies.contains(&study.study_instance_uid) {
                                        touched_studies.push(study.study_instance_uid.clone());
                                    }
                                }
                            }
                            fresh.extend(found);
                        }
                        Err(e) => {
                            log::warn!(
                                "change feed: query for new patient {patient_id} failed: {e}"
                            );
                            missing.push(patient_id.clone());
                        }
                    }
                    // A study the feed named that the query did not return is
                    // still worth listing: `apply_study_refresh` uses the
                    // touched set to remove studies that no longer exist.
                    for uid in studies {
                        if !touched_studies.contains(&uid) {
                            touched_studies.push(uid);
                        }
                    }
                }
                if fresh.is_empty() && missing.is_empty() {
                    return;
                }
                let _ = tx.send(TaskResult::TreePatientDiscovered {
                    browser_ids,
                    touched_studies,
                    fresh,
                    missing,
                });
                ctx.request_repaint();
            });
        }
    }

    /// Insert patients the feed turned up into the tree (plan-43).
    pub(super) fn on_tree_patient_discovered(
        &mut self,
        browser_ids: &[u64],
        touched_studies: &[String],
        fresh: Vec<crate::backend::Patient>,
        missing: &[String],
    ) {
        let mut added = false;
        for id in browser_ids {
            let Some(bi) = self.browser_idx_by_id(*id) else {
                continue;
            };
            if self.browser_tabs[bi].loading_patients {
                continue;
            }
            let tab = &mut self.browser_tabs[bi];
            if !missing.is_empty() {
                // Something exists that this view cannot show.
                tab.folder_changed = true;
            }
            if fresh.is_empty() {
                continue;
            }
            let mut cursor = crate::app::tree_update::TreeCursor {
                patients: &mut tab.patients,
                state: &mut tab.tree_state,
                selection: &mut tab.selection,
            };
            let outcome = crate::app::tree_update::apply_study_refresh(
                &mut cursor,
                touched_studies,
                fresh.clone(),
            );
            if outcome.structural {
                added = true;
                // Search marks are positional indices into the patient tree and
                // have no identity to re-key by; recomputing them is the
                // search's job.
                tab.search_marks.clear();
            }
            // Mark the patient however the insert went: an arrival is news
            // whether it created the row or filled in a study on one.
            for patient in &fresh {
                tab.changed_patients.insert(patient.patient_id.clone());
            }
        }
        if added {
            self.status = "New patient on the server.".to_owned();
        }
    }

    /// Bring open Patient Overview tabs up to date from a change report.
    ///
    /// Targets by study: each open overview is refreshed for the changed
    /// studies it actually holds, and flagged stale for anything it cannot
    /// apply incrementally (plan-43 §6).
    fn refresh_overviews_for_changes(
        &mut self,
        browser_ids: &[u64],
        scopes: &[crate::backend::watch::ChangedScope],
        truncated: bool,
        ctx: &egui::Context,
    ) {
        // Which overview tabs on the reporting connection exist, and for which
        // patient — the same patient opened from another source has its own
        // overview, which this report says nothing about. Collected first: the
        // refresh calls take `&mut self`.
        let overviews: Vec<(TabId, String)> = self
            .instance_tabs
            .iter()
            .filter_map(|tab| match &tab.content {
                TabContent::PatientOverview {
                    viewer, browser_id, ..
                } if browser_ids.contains(browser_id) => Some((tab.id, viewer.patient_id.clone())),
                _ => None,
            })
            .collect();
        if overviews.is_empty() {
            return;
        }

        if truncated {
            // Nothing is named, so nothing can be targeted. The banner is the
            // honest signal.
            for (tab_id, _) in overviews {
                self.flag_overview_stale(tab_id);
            }
            return;
        }

        for (tab_id, patient_id) in overviews {
            let studies: Vec<String> = scopes
                .iter()
                .filter(|s| s.patient_id == patient_id)
                .filter_map(|s| s.study_instance_uid.clone())
                .collect();
            if studies.is_empty() {
                // A patient-granularity feed, or a change with no study named:
                // there is nothing to target, so say so rather than guessing.
                if scopes.iter().any(|s| s.patient_id == patient_id) {
                    self.flag_overview_stale(tab_id);
                }
                continue;
            }

            let (in_scope, outside) = self.split_overview_scope(tab_id, &studies);
            if outside {
                // A study this tab was never opened across. Widening the scope
                // would mean inventing the StudyScope fields the feed does not
                // carry, so this is the banner's case.
                self.flag_overview_stale(tab_id);
            }
            if in_scope.is_empty() {
                continue;
            }
            self.refresh_series_overview_studies(tab_id, &in_scope, ctx);
            self.refresh_rt_bundles_for_changes(tab_id, ctx);
        }
    }

    /// Split changed studies into "this tab's Series half covers it" and
    /// "something fell outside".
    fn split_overview_scope(&self, tab_id: TabId, studies: &[String]) -> (Vec<String>, bool) {
        let Some(tab) = self.tab_by_id(tab_id) else {
            return (Vec::new(), false);
        };
        let TabContent::PatientOverview { series_scope, .. } = &tab.content else {
            return (Vec::new(), false);
        };
        let mut inside = Vec::new();
        let mut outside = false;
        for uid in studies {
            if series_scope.contains(uid) {
                inside.push(uid.clone());
            } else {
                outside = true;
            }
        }
        (inside, outside)
    }

    pub(super) fn flag_overview_stale(&mut self, tab_id: TabId) {
        let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) else {
            return;
        };
        let TabContent::PatientOverview { stale, .. } = &mut tab.content else {
            return;
        };
        if *stale {
            return;
        }
        *stale = true;
        // The strip paints `tab.label` directly and sizes itself from it, so the
        // marker goes in the label rather than into the strip's own drawing —
        // the tab has to carry the signal while it is not the active one.
        tab.label = crate::app::tree_actions::OVERVIEW_LABEL_STALE.to_owned();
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

    /// Partial results of a running top-level query (plan-45 §3.3). Only
    /// queued here; [`apply_partial_patients`](Self::apply_partial_patients)
    /// merges them at a bounded rate.
    pub(super) fn on_patients_partial(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        patients: Vec<Patient>,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        let tab = &mut self.browser_tabs[bi];
        if query_gen != tab.query_generation || !tab.loading_patients {
            return; // superseded or stopped
        }
        tab.partial_inbox.extend(patients);
    }

    /// Merge queued partial results into every loading tab whose last merge is
    /// at least [`PARTIAL_APPLY_INTERVAL`] ago. The first batch of a query is
    /// merged at once, so a warm filesystem index shows up immediately.
    pub(super) fn apply_partial_patients(&mut self, ctx: &egui::Context) {
        use crate::app::browser_tab::PARTIAL_APPLY_INTERVAL;
        for bi in 0..self.browser_tabs.len() {
            let tab = &self.browser_tabs[bi];
            if tab.partial_inbox.is_empty() || !tab.loading_patients {
                continue;
            }
            if tab
                .partial_applied_at
                .is_some_and(|at| at.elapsed() < PARTIAL_APPLY_INTERVAL)
            {
                // Not due yet; make sure a frame comes when it is, even with
                // no other activity.
                ctx.request_repaint_after(PARTIAL_APPLY_INTERVAL);
                continue;
            }
            self.flush_partial_patients(bi);
            let n = self.browser_tabs[bi].patients.len();
            self.status = format!(
                "{}Loading… {n} patient(s) so far",
                self.tab_status_prefix(bi)
            );
            // A deep link can jump as soon as its study is in the tree.
            self.try_progress_pending_navigation(bi, ctx);
        }
    }

    /// Merge everything in the tab's partial inbox into its tree now.
    pub(in crate::app) fn flush_partial_patients(&mut self, bi: usize) {
        let tab = &mut self.browser_tabs[bi];
        let incoming = std::mem::take(&mut tab.partial_inbox);
        if incoming.is_empty() {
            return;
        }
        let mut cursor = crate::app::tree_update::TreeCursor {
            patients: &mut tab.patients,
            state: &mut tab.tree_state,
            selection: &mut tab.selection,
        };
        let outcome = crate::app::tree_update::merge_patients(&mut cursor, incoming);
        if outcome.structural {
            // Positional; nothing to re-key them by (search is blocked while
            // loading, so these can only be left over).
            tab.search_marks.clear();
        }
        tab.partial_applied_at = Some(std::time::Instant::now());
    }

    /// Re-read the filesystem studies whose series or instances were read from
    /// the index while the scan was still filling it (plan-45 §3.5).
    ///
    /// A study with a load still in flight is left in the set; its load
    /// finishing calls this again. Everything else is re-read off the UI thread
    /// and applied by [`on_study_reloaded`](Self::on_study_reloaded), keeping
    /// the user's expansion.
    fn reread_studies_read_during_scan(&mut self, bi: usize, ctx: &egui::Context) {
        let tab = &mut self.browser_tabs[bi];
        if tab.loading_patients || tab.read_during_scan.is_empty() {
            return;
        }
        let Some(backend) = tab.backend.clone() else {
            return;
        };
        let mut jobs: Vec<(StudyKey, Vec<String>)> = Vec::new();
        let uids: Vec<String> = tab.read_during_scan.iter().cloned().collect();
        for uid in uids {
            let found = tab.patients.iter().enumerate().find_map(|(pi, p)| {
                p.studies
                    .iter()
                    .position(|s| s.study_instance_uid == uid)
                    .map(|si| (pi, si))
            });
            let Some((pi, si)) = found else {
                tab.read_during_scan.remove(&uid); // no longer in the tree
                continue;
            };
            // Field-level, not `tab.study()`: `read_during_scan` is mutated
            // below while the study is still borrowed.
            let Some(study) = tab.patients.get(pi).and_then(|p| p.studies.get(si)) else {
                continue;
            };
            let busy = study.load_state == crate::backend::LoadState::Loading
                || study
                    .series
                    .iter()
                    .any(|s| s.load_state == crate::backend::LoadState::Loading);
            if busy {
                continue;
            }
            tab.read_during_scan.remove(&uid);
            if study.load_state != crate::backend::LoadState::Loaded {
                continue; // nothing on screen was read from the partial index
            }
            let loaded_series: Vec<String> = study
                .series
                .iter()
                .filter(|s| s.load_state == crate::backend::LoadState::Loaded)
                .map(|s| s.series_instance_uid.clone())
                .collect();
            if let Some(key) = StudyKey::of(&tab.patients, pi, si) {
                jobs.push((key, loaded_series));
            }
        }
        if jobs.is_empty() {
            return;
        }

        let browser_id = tab.id;
        let query_gen = tab.query_generation;
        self.spawn_study_reread(browser_id, query_gen, backend, jobs, ctx);
    }

    /// Record that a filesystem study's series or instances were just read,
    /// and — once the scan is over — re-read the ones that were read during it.
    fn note_study_read(&mut self, bi: usize, study_uid: &str, ctx: &egui::Context) {
        let tab = &mut self.browser_tabs[bi];
        if !tab.is_filesystem() {
            return;
        }
        if tab.loading_patients {
            tab.read_during_scan.insert(study_uid.to_owned());
        } else if tab.read_during_scan.contains(study_uid) {
            // A load that started during the scan and finished after it.
            self.reread_studies_read_during_scan(bi, ctx);
        }
    }

    pub(super) fn on_study_reloaded(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        study: &StudyKey,
        series: Vec<Series>,
        instances: Vec<(String, Vec<Instance>)>,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        let tab = &mut self.browser_tabs[bi];
        if query_gen != tab.query_generation {
            return; // tree was rebuilt since
        }
        let mut cursor = crate::app::tree_update::TreeCursor {
            patients: &mut tab.patients,
            state: &mut tab.tree_state,
            selection: &mut tab.selection,
        };
        if crate::app::tree_update::apply_study_reload(&mut cursor, study, series, instances) {
            tab.search_marks.clear();
            restore_mark_ancestors(tab, study);
        }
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
        if query_gen != self.browser_tabs[bi].query_generation
            || !self.browser_tabs[bi].loading_patients
        {
            // Superseded or stopped — discard.
            return;
        }
        self.browser_tabs[bi].loading_patients = false;
        self.browser_tabs[bi].patients_load_progress = None;
        self.browser_tabs[bi].query_checkin = None;
        self.browser_tabs[bi].query_cancel = None;
        let showed_partials = self.browser_tabs[bi].partial_applied_at.take().is_some();
        if result.is_ok() {
            // The final result supersedes whatever partials are still queued.
            self.browser_tabs[bi].partial_inbox.clear();
        }
        match result {
            Ok(patients) if showed_partials => {
                // The user may have been browsing the partial tree; reconcile
                // it with the result instead of rebuilding it (plan-45 §3.4).
                // New patients land at their sorted position, as in a rebuild.
                let tab = &mut self.browser_tabs[bi];
                let mut cursor = crate::app::tree_update::TreeCursor {
                    patients: &mut tab.patients,
                    state: &mut tab.tree_state,
                    selection: &mut tab.selection,
                };
                let outcome = crate::app::tree_update::reconcile_patients(&mut cursor, patients);
                if outcome.structural {
                    tab.search_marks.clear();
                }
                self.status = format!(
                    "Connected: {}  ({} patients)",
                    self.browser_tabs[bi].address,
                    self.browser_tabs[bi].patients.len()
                );
                // A complete, unfiltered answer: exactly what the next connect
                // should paint (plan-46 §4.6). The tree is current, so it is no
                // longer a view of the past.
                self.store_archive_snapshot(bi, true, SnapshotOrigin::Sweep);
                self.browser_tabs[bi].browse_hint = BrowseHint::None;
                self.reread_studies_read_during_scan(bi, ui.ctx());
                self.try_progress_pending_navigation(bi, ui.ctx());
                self.try_finish_bundle_restore(browser_id, ui.ctx());
                self.try_finish_overview_reload(bi, ui.ctx());
            }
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
                tab.multi_selection.clear();
                self.status = format!(
                    "Connected: {}  ({} patients)",
                    self.browser_tabs[bi].address,
                    self.browser_tabs[bi].patients.len()
                );
                self.store_archive_snapshot(bi, true, SnapshotOrigin::Sweep);
                self.browser_tabs[bi].browse_hint = BrowseHint::None;
                self.try_progress_pending_navigation(bi, ui.ctx());
                // A `.dwz` restore waits here: its viewer tabs can only be
                // opened once the extracted archive has been indexed.
                self.try_finish_bundle_restore(browser_id, ui.ctx());
                // A Patient Overview asked to be rebuilt: its scope is derived
                // from this tree, so now is the first moment it can be correct.
                self.try_finish_overview_reload(bi, ui.ctx());
            }
            Err(e) => {
                let msg = e.to_string();
                // Whatever the query found before failing stays browsable.
                self.flush_partial_patients(bi);
                self.browser_tabs[bi].partial_applied_at = None;
                self.browser_tabs[bi].read_during_scan.clear();
                let shown = self.browser_tabs[bi].patients.len();
                // Whatever the query found before failing is still worth
                // painting next time — but marked partial, so a probe against
                // it can only answer `Unknown` (plan-46 §4.6). A tree that is
                // still the painted snapshot is left alone; see
                // `store_archive_snapshot`. The cached hint therefore stays up:
                // nothing brought it up to date.
                self.store_archive_snapshot(bi, false, SnapshotOrigin::Sweep);
                // The status bar is overwritten by the next action; the header
                // above a still-cached tree is where the failure must stay.
                if let BrowseHint::Cached { failure, .. } = &mut self.browser_tabs[bi].browse_hint {
                    *failure = Some(msg.clone());
                }
                if bi != self.active_browser || !self.try_open_tls_prompt_for_current_error(&msg) {
                    self.status = if shown > 0 {
                        format!("Error: {e} — showing the {shown} patient(s) found before it")
                    } else {
                        format!("Error: {e}")
                    };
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
        study: &StudyKey,
        series: Series,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation {
            return; // tree was rebuilt since this stream started
        }
        let Some((pi, si)) = study.resolve(&self.browser_tabs[bi].patients) else {
            log::debug!("series stream: study {} left the tree", study.study_uid);
            return;
        };
        let tab = &mut self.browser_tabs[bi];
        let Some(study) = tab.study_mut(pi, si) else {
            return;
        };
        study.series.push(series);
        let loaded = study.series.len();
        tab.tree_state.series_open[pi][si].push(false);
        self.status = format!("{}Loading series... ({loaded})", self.tab_status_prefix(bi));
    }

    pub(super) fn on_series_stream_done(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        study: &StudyKey,
        result: Result<(), BackendError>,
        ui: &mut egui::Ui,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        if query_gen != self.browser_tabs[bi].query_generation {
            return; // tree was rebuilt since this stream started
        }
        let Some((pi, si)) = study.resolve(&self.browser_tabs[bi].patients) else {
            log::debug!(
                "series stream done: study {} left the tree",
                study.study_uid
            );
            // A search may have been waiting for this list; it can no longer
            // complete over the scope it was started on.
            self.abandon_search(bi);
            return;
        };
        match result {
            Ok(()) => {
                let Some(study) = self.browser_tabs[bi].study_mut(pi, si) else {
                    return;
                };
                study.load_state = crate::backend::LoadState::Loaded;
                let n = study.series.len();
                self.status = format!("{}{}", self.tab_status_prefix(bi), series_load_report(n));
                self.try_progress_pending_navigation(bi, ui.ctx());
            }
            Err(e) => {
                if let Some(study) = self.browser_tabs[bi].study_mut(pi, si) {
                    study.load_state = crate::backend::LoadState::Error(e.to_string());
                }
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
        self.note_study_read(bi, &study.study_uid, ui.ctx());
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_instances_loaded(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        study: &StudyKey,
        series_uid: &str,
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
        let Some((pi, si, ri)) = study.resolve_series(&self.browser_tabs[bi].patients, series_uid)
        else {
            log::debug!("instances loaded: series {series_uid} left the tree");
            if search_gen.is_some_and(|g| g == self.browser_tabs[bi].search.generation) {
                self.abandon_search(bi);
            }
            return;
        };
        match result {
            Ok(mut instances) => {
                let n = instances.len();
                let Some(series) = self.browser_tabs[bi].series_mut(pi, si, ri) else {
                    return;
                };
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
                    if let Some(series) = self.browser_tabs[bi].series_mut(pi, si, ri) {
                        series.load_state = crate::backend::LoadState::Error(e.to_string());
                    }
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
        self.note_study_read(bi, &study.study_uid, ui.ctx());
    }

    pub(super) fn on_instance_file_ready(
        &mut self,
        tab_id: TabId,
        series_desc: String,
        inst_num: String,
        result: Result<DefaultDicomObject, BackendError>,
        edit_path: Option<std::path::PathBuf>,
        raw: Option<crate::dicomhelper::raw_bytes::RawInstance>,
    ) {
        let review_before_save = self.review_attribute_saves;
        match result {
            Ok(obj) => {
                if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) {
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
                            viewer,
                            loading,
                            edit,
                            path,
                            ..
                        } => {
                            Self::apply_edit_capability(
                                viewer,
                                edit,
                                path,
                                obj,
                                edit_path,
                                review_before_save,
                            );
                            viewer.set_raw(raw);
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
                        TabContent::EncapsulatedPdf {
                            viewer,
                            loading,
                            sop_uid,
                            ..
                        } => {
                            viewer.load_object(&obj, sop_uid);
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
                if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) {
                    match &mut tab.content {
                        TabContent::Attribute { loading, .. }
                        | TabContent::StructuredReport { loading, .. }
                        | TabContent::EncapsulatedPdf { loading, .. } => {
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

/// Re-mark a study and its patient when a series that just appeared under it is
/// marked (plan-47 §4.3.1).
///
/// A series the feed named before its row existed is marked on its own
/// (`apply_change_report` says why), and a scoped reload clears the ancestor
/// marks it answered at study level. The row arriving is the first moment the
/// chain down to it can be drawn again — without it, a collapsed study would
/// hide the very series the feed reported.
fn restore_mark_ancestors(tab: &mut crate::app::browser_tab::BrowserTab, study: &StudyKey) {
    let Some((pi, si)) = study.resolve(&tab.patients) else {
        return;
    };
    let Some(node) = tab.patients.get(pi).and_then(|p| p.studies.get(si)) else {
        return;
    };
    let any_marked = node
        .series
        .iter()
        .any(|s| tab.changed_series.contains(&s.series_instance_uid));
    if any_marked {
        tab.changed_studies.insert(study.study_uid.clone());
        tab.changed_patients.insert(study.patient_id.clone());
    }
}

/// The studies a change-feed report says changed, as far as this tab can tell:
/// a study-level scope names its study; a patient-level one stands for every
/// study the tree shows for that patient. Their cached instances may no longer
/// be what the archive holds (plan-50 §4.5).
fn changed_studies(
    tab: &crate::app::browser_tab::BrowserTab,
    scopes: &[crate::backend::watch::ChangedScope],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for scope in scopes {
        match &scope.study_instance_uid {
            Some(uid) => out.push(uid.clone()),
            None => out.extend(
                tab.patients
                    .iter()
                    .filter(|p| p.patient_id == scope.patient_id)
                    .flat_map(|p| p.studies.iter().map(|s| s.study_instance_uid.clone())),
            ),
        }
    }
    out.sort();
    out.dedup();
    out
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
            // A patient this tree does not have. The badge is *not* raised here:
            // `discover_new_patients` is about to ask the archive for them, and
            // only its answer says whether they belong in this view. Deciding
            // now would flag a patient that is about to appear.
            continue;
        };

        // Mark the deepest coordinate that actually has a row, and every
        // ancestor above it. Marking only the deepest would hide the signal
        // whenever the user collapses the patient; marking the chain traces the
        // path down to what moved, the way a file tree propagates a modified
        // marker to parent folders.
        let mut deepest_marked_new = false;

        if let Some(study_uid) = &scope.study_instance_uid {
            if patient
                .studies
                .iter()
                .any(|s| &s.study_instance_uid == study_uid)
            {
                // The series UID is marked whether or not a row for it exists
                // yet. Marks are keyed by identity, so a mark may precede its
                // row: when the series list is refreshed the new series renders
                // already marked. Requiring the row to exist first would mean
                // the series that *just arrived* — the whole point — could
                // never be marked.
                if let Some(series_uid) = &scope.series_instance_uid {
                    deepest_marked_new |= tab.changed_series.insert(series_uid.clone());
                }
                deepest_marked_new |= tab.changed_studies.insert(study_uid.clone());
            } else {
                // The study itself is new or not loaded; the patient row is as
                // deep as this tree can point.
                tab.folder_changed = true;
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

    /// A study a cached tree still lists but the archive no longer has: the
    /// expand issues a live `query_series`, which is what makes it safe, and
    /// the empty answer has to *say* so rather than read as a quiet success
    /// (plan-46 §9.1).
    #[test]
    fn a_study_the_archive_answered_with_nothing_says_so() {
        let report = series_load_report(0);
        assert!(report.contains("no series"), "{report}");
        assert!(report.contains("removed from the archive"), "{report}");
    }

    #[test]
    fn an_ordinary_series_load_still_reports_its_count() {
        assert_eq!(series_load_report(7), "Loaded 7 series");
    }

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
    fn an_unknown_patient_marks_nothing_yet() {
        // No row to mark and — deliberately — no badge either: whether this
        // patient belongs in the tab's (possibly filtered) view is the
        // archive's answer to give, and `discover_new_patients` is about to ask.
        // Raising the badge here would flag a patient that is about to appear.
        let mut tab = tab_with(vec![patient("P1")]);
        let marked = apply_change_report(&mut tab, &[ChangedScope::patient("P9")], false);
        assert_eq!(marked, 0);
        assert!(tab.changed_patients.is_empty());
        assert!(
            !tab.folder_changed,
            "the badge decision waits for the discovery query"
        );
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
    fn a_mark_may_precede_its_row() {
        // The common case for "a new series arrived": series are loaded lazily,
        // so the series that just appeared has no row *yet*. Marks are keyed by
        // UID, so the mark is recorded anyway and the row renders already marked
        // once the study's series list is refreshed. Requiring the row to exist
        // first would mean the series this whole feature exists for could never
        // be marked.
        let mut tab = tab_with(vec![patient_with("P1", vec![study("S1", &["R1"])])]);
        let marked =
            apply_change_report(&mut tab, &[scope("P1", Some("S1"), Some("R_NEW"))], false);
        assert_eq!(marked, 1);
        assert!(tab.changed_series.contains("R_NEW"));
        assert!(tab.changed_studies.contains("S1"));
        assert!(tab.changed_patients.contains("P1"));
        assert!(
            !tab.folder_changed,
            "the study could be marked, so the coarse badge is not needed"
        );

        // The row arrives (the series re-query landed): it is already marked,
        // with no second report needed.
        let series_uids: Vec<&str> = vec!["R1", "R_NEW"];
        tab.patients[0].studies[0].series = series_uids.iter().map(|u| series(u)).collect();
        assert!(
            tab.patients[0].studies[0]
                .series
                .iter()
                .any(|se| tab.changed_series.contains(&se.series_instance_uid)),
            "the new row renders marked as soon as it exists"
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
    fn a_study_outside_the_tree_marks_only_the_patient() {
        // Between "the patient is here" and "this study is here" there is
        // nothing to point at, so the coarse badge carries it.
        let mut tab = tab_with(vec![patient_with("P1", vec![study("S1", &["R1"])])]);
        apply_change_report(&mut tab, &[scope("P1", Some("S_OTHER"), Some("R9"))], false);
        assert!(
            tab.changed_studies.is_empty(),
            "a study with no row must not be marked"
        );
        assert!(
            tab.changed_series.is_empty(),
            "a series under an unknown study must not be marked either"
        );
        assert!(tab.changed_patients.contains("P1"));
        assert!(tab.folder_changed);
    }

    // ── Overview dispatch (plan-43 §6) ────────────────────────────────────

    /// `split_overview_scope`'s decision, without an app: which changed studies
    /// a scope covers, and whether anything fell outside it.
    fn split(scope: &[&str], changed: &[&str]) -> (Vec<String>, bool) {
        let mut inside = Vec::new();
        let mut outside = false;
        for uid in changed {
            if scope.contains(uid) {
                inside.push((*uid).to_owned());
            } else {
                outside = true;
            }
        }
        (inside, outside)
    }

    #[test]
    fn a_change_inside_the_scope_refreshes_and_does_not_flag_stale() {
        let (inside, outside) = split(&["S1", "S2"], &["S2"]);
        assert_eq!(inside, vec!["S2"]);
        assert!(
            !outside,
            "a study the tab holds is merged, not banner-flagged"
        );
    }

    #[test]
    fn a_change_outside_the_scope_flags_stale() {
        // Widening the scope from a feed entry would mean inventing the
        // StudyScope description and date the feed does not carry, so this is
        // the banner's case rather than a silent partial update.
        let (inside, outside) = split(&["S1"], &["S_NEW"]);
        assert!(inside.is_empty());
        assert!(outside);
    }

    #[test]
    fn a_mixed_report_does_both() {
        // One poll can name a study the tab holds and one it does not; the
        // holdable half must still be merged rather than deferred to the banner.
        let (inside, outside) = split(&["S1"], &["S1", "S_NEW"]);
        assert_eq!(inside, vec!["S1"]);
        assert!(outside);
    }

    // -- The mark chain after a deep reload (plan-47) ----------------------

    #[test]
    fn a_series_that_arrives_marked_re_marks_its_study_and_patient() {
        // The feed marked a series before its row existed, and the scoped
        // reload then answered the study-level mark. The row arriving is where
        // the chain down to it gets drawn again.
        let mut tab = tab_with(vec![patient_with("P1", vec![study("S1", &["R1", "R2"])])]);
        tab.changed_series.insert("R2".to_owned());

        restore_mark_ancestors(
            &mut tab,
            &StudyKey {
                patient_id: "P1".to_owned(),
                study_uid: "S1".to_owned(),
            },
        );

        assert!(tab.changed_studies.contains("S1"));
        assert!(tab.changed_patients.contains("P1"));
    }

    #[test]
    fn a_study_with_no_marked_series_is_left_unmarked() {
        let mut tab = tab_with(vec![patient_with("P1", vec![study("S1", &["R1"])])]);

        restore_mark_ancestors(
            &mut tab,
            &StudyKey {
                patient_id: "P1".to_owned(),
                study_uid: "S1".to_owned(),
            },
        );

        assert!(tab.changed_studies.is_empty());
        assert!(tab.changed_patients.is_empty());
    }
}
