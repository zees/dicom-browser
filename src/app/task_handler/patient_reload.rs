//! Reloading one patient's subtree with a scoped query (plan-47).
//!
//! The tree's only other refresh is `refresh_tab_from_backend`, which empties
//! the tab and re-runs the whole top-level query — losing the user's expansion,
//! their selection and every lazily-loaded series list, to learn that one
//! patient gained a study. This is the narrow verb:
//!
//! > **Reloading patient P leaves P's subtree equal to what a fresh full query
//! > would have produced for P, and leaves every other patient — and every
//! > positional side-array outside P — untouched.**
//!
//! Two depths, and the boundary is a rule rather than a heuristic (plan-47
//! §4.1): the patient's *study list* always, and — only for studies that are
//! already `Loaded` — their series and the instances of series that were
//! loaded. Never load what was not loaded; a collapsed study stays
//! `NotLoaded` and is fetched on expand, as always.

use std::sync::Arc;

use crate::app::browser_tab::BrowserTab;
use crate::app::tree_update::{StudyKey, TreeCursor, UpdateOutcome, reconcile_scopes};
use crate::backend::watch::{ChangedScope, WatchableRoot};
use crate::backend::{BackendError, LoadState, Patient, StudyQuery};

use super::super::DicomBrowserApp;
use super::super::types::TaskResult;

/// "1 study" / "3 studies".
fn studies(n: usize) -> String {
    if n == 1 {
        "1 study".to_owned()
    } else {
        format!("{n} studies")
    }
}

/// The study UIDs of the first tree row with this patient ID, narrowed to
/// `study_uid` when the reload is study-scoped.
///
/// The *first* row, matching `merge_patients` and `reconcile_scopes`: patient
/// IDs are not unique in the wild, and the merge and the reload have to agree
/// on which row they mean (plan-47 §5.5).
fn scoped_studies(tab: &BrowserTab, patient_id: &str, study_uid: Option<&str>) -> Vec<String> {
    let Some(patient) = tab.patients.iter().find(|p| p.patient_id == patient_id) else {
        return Vec::new();
    };
    patient
        .studies
        .iter()
        .map(|s| s.study_instance_uid.clone())
        .filter(|uid| study_uid.is_none_or(|want| want == uid))
        .collect()
}

/// Re-read one patient through the watcher's downstream instead of through a
/// query (plan-47 §4.6).
///
/// `query_studies` on the filesystem backend runs `scan_and_sync` over the
/// whole root, so a menu entry called *Reload patient* must not call it: the
/// obvious call is the one thing this action may not cost. Instead the index
/// is narrowed to the patient's own directories, those are reconciled, and the
/// touched studies are read back from the index — the watcher's path with a
/// different trigger.
///
/// Returns the answer and whether the index could *not* be narrowed, in which
/// case nothing was rescanned and the caller has to say so.
fn reload_from_index(
    watch: &dyn WatchableRoot,
    patient_id: &str,
    known_studies: &[String],
) -> (Result<Vec<Patient>, BackendError>, bool) {
    let mut study_uids = known_studies.to_vec();
    let mut index_only = true;
    match watch.patient_paths(patient_id) {
        Ok(Some(paths)) => {
            index_only = false;
            match watch.sync_paths(&paths) {
                Ok(delta) => {
                    // A study that only exists in a *new* subfolder arrives
                    // here; the known set alone would never mention it.
                    for uid in delta.study_uids() {
                        if !study_uids.contains(&uid) {
                            study_uids.push(uid);
                        }
                    }
                }
                Err(e) => return (Err(e), false),
            }
        }
        // `None` means "no narrowing was possible" — never "nothing changed".
        Ok(None) => {}
        Err(e) => return (Err(e), false),
    }
    (watch.refresh_studies(&study_uids), index_only)
}

impl DicomBrowserApp {
    /// Reload one patient's subtree, addressed by patient ID (plan-47 §4.2).
    pub(in crate::app) fn start_patient_reload(
        &mut self,
        bi: usize,
        pi: usize,
        ctx: &egui::Context,
    ) {
        let Some(patient) = self.browser_tabs[bi].patients.get(pi) else {
            return; // the row went away between the click and this frame
        };
        let patient_id = patient.patient_id.clone();
        self.start_scoped_reload(bi, patient_id, None, ctx);
    }

    /// Reload one study — the same machinery narrowed (plan-47 §7 phase 4).
    pub(in crate::app) fn start_study_reload(
        &mut self,
        bi: usize,
        pi: usize,
        si: usize,
        ctx: &egui::Context,
    ) {
        let Some(study) = self.browser_tabs[bi]
            .patients
            .get(pi)
            .and_then(|p| p.studies.get(si))
        else {
            return;
        };
        let study_uid = study.study_instance_uid.clone();
        let Some(patient) = self.browser_tabs[bi].patient(pi) else {
            return;
        };
        let patient_id = patient.patient_id.clone();
        self.start_scoped_reload(bi, patient_id, Some(study_uid), ctx);
    }

    /// Start the scoped re-query. Positional indices stop here: nothing below
    /// this point knows anything but the patient ID and the study UID.
    fn start_scoped_reload(
        &mut self,
        bi: usize,
        patient_id: String,
        study_uid: Option<String>,
        ctx: &egui::Context,
    ) {
        if let Some(reason) = crate::ui::tree_view::reload_blocked(
            &patient_id,
            self.browser_tabs[bi].loading_patients,
            &self.browser_tabs[bi].reloading_patients,
        ) {
            self.status = format!("Cannot reload: {reason}.");
            return;
        }
        let Some(backend) = self.browser_tabs[bi].backend.clone() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let watch = self.browser_tabs[bi].watch_backend.clone();
        let known_studies =
            scoped_studies(&self.browser_tabs[bi], &patient_id, study_uid.as_deref());

        // The same filter this tab's own query would use: the address bar's
        // search applies to the active tab only, exactly as in
        // `refresh_tab_from_backend` and `discover_new_patients`. Testing it
        // locally instead would be a second implementation of the archive's
        // own matching, free to disagree with it (plan-47 §4.5).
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
        // The index path is unfiltered, and the filter is a patient-name one:
        // a patient row that is in the tree matched it, so every study under it
        // matches too. Saying "filtered" there would mislead the status line.
        let filtered = search_value.is_some() && watch.is_none();

        let tab = &mut self.browser_tabs[bi];
        tab.reloading_patients.insert(patient_id.clone());
        let browser_id = tab.id;
        let query_gen = tab.query_generation;
        let scope_label = study_uid
            .as_ref()
            .map_or_else(String::new, |_| "a study of ".to_owned());
        self.status = format!(
            "{}Reloading {scope_label}{}…",
            self.tab_status_prefix(bi),
            patient_label(&self.browser_tabs[bi], &patient_id)
        );

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let (result, index_only) = match watch.as_deref() {
                Some(watch) => reload_from_index(watch, &patient_id, &known_studies),
                None => {
                    let query = StudyQuery {
                        patient_id: Some(patient_id.clone()),
                        patient_name: search_value,
                        ..StudyQuery::default()
                    };
                    (backend.query_studies(&query), false)
                }
            };
            let _ = tx.send(TaskResult::PatientReloaded {
                browser_id,
                query_gen,
                patient_id,
                study_uid,
                filtered,
                index_only,
                result,
            });
            ctx.request_repaint();
        });
    }

    /// Merge a scoped re-query into the tree (plan-47 §4.3).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_patient_reloaded(
        &mut self,
        browser_id: u64,
        query_gen: u64,
        patient_id: &str,
        study_uid: Option<&str>,
        filtered: bool,
        index_only: bool,
        result: Result<Vec<Patient>, BackendError>,
        ctx: &egui::Context,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        self.browser_tabs[bi].reloading_patients.remove(patient_id);
        if query_gen != self.browser_tabs[bi].query_generation
            || self.browser_tabs[bi].loading_patients
        {
            // A full query supersedes a scoped one; it is the fresher answer
            // and it owns the tree while it runs (plan-47 §5.4).
            return;
        }
        let prefix = self.tab_status_prefix(bi);
        let label = patient_label(&self.browser_tabs[bi], patient_id);

        let outcome =
            match apply_patient_reload(&mut self.browser_tabs[bi], patient_id, study_uid, result) {
                Ok(outcome) => outcome,
                Err(e) => {
                    log::warn!("reload of patient {patient_id} failed: {e}");
                    self.status = format!("{prefix}Reload of {label} failed: {e}");
                    return;
                }
            };

        self.status = format!(
            "{prefix}{}",
            reload_report(&label, &outcome, filtered, index_only)
        );
        // Cached instances of a study the archive changed or dropped are no
        // longer evidence of what it holds (plan-50 §4.5). Under a filter a
        // removal only means "no longer matches", so it is not one.
        let stale: Vec<String> = outcome
            .updated
            .iter()
            .chain(outcome.removed.iter().filter(|_| !filtered))
            .map(|(_, study)| study.clone())
            .collect();
        self.forget_cached_studies(bi, stale);

        // Only now is the surviving set known: re-querying the series of a
        // study the reconcile just removed would be wasted work (§4.3, step 5).
        self.start_deep_reload(bi, patient_id, study_uid, ctx);
    }

    /// The deep half: for each surviving study that is `Loaded`, its series,
    /// and the instances of the series that had them. Comes back through the
    /// existing `StudyReloaded` path.
    fn start_deep_reload(
        &mut self,
        bi: usize,
        patient_id: &str,
        study_uid: Option<&str>,
        ctx: &egui::Context,
    ) {
        let tab = &self.browser_tabs[bi];
        let Some(backend) = tab.backend.clone() else {
            return;
        };
        let Some(patient) = tab.patients.iter().find(|p| p.patient_id == patient_id) else {
            return; // the reconcile removed it
        };
        let mut jobs: Vec<(StudyKey, Vec<String>)> = Vec::new();
        for study in &patient.studies {
            if study_uid.is_some_and(|want| want != study.study_instance_uid) {
                continue;
            }
            // Never load what was not loaded (§4.1), and never race a load that
            // is already in flight for the same node.
            if study.load_state != LoadState::Loaded
                || study
                    .series
                    .iter()
                    .any(|s| s.load_state == LoadState::Loading)
            {
                continue;
            }
            let loaded_series: Vec<String> = study
                .series
                .iter()
                .filter(|s| s.load_state == LoadState::Loaded)
                .map(|s| s.series_instance_uid.clone())
                .collect();
            jobs.push((
                StudyKey {
                    patient_id: patient_id.to_owned(),
                    study_uid: study.study_instance_uid.clone(),
                },
                loaded_series,
            ));
        }
        if jobs.is_empty() {
            return;
        }
        self.spawn_study_reread(tab.id, tab.query_generation, backend, jobs, ctx);
    }

    /// The shared deep-half worker: re-read a set of studies' series, and the
    /// instances of the series named with them.
    ///
    /// One body, two drivers (plan-47 §4.3): the post-scan re-read
    /// (`reread_studies_read_during_scan`, plan-45 §3.5) and the scoped reload.
    pub(super) fn spawn_study_reread(
        &self,
        browser_id: u64,
        query_gen: u64,
        backend: Arc<dyn crate::backend::DicomBackend>,
        jobs: Vec<(StudyKey, Vec<String>)>,
        ctx: &egui::Context,
    ) {
        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for (study, loaded_series) in jobs {
                let series = match backend.query_series(&study.study_uid) {
                    Ok(series) => series,
                    Err(e) => {
                        // The study keeps the series list it has, which is the
                        // last thing known to be true about it.
                        log::warn!("re-read of study {} failed: {e}", study.study_uid);
                        continue;
                    }
                };
                let instances: Vec<(String, Vec<crate::backend::Instance>)> = loaded_series
                    .into_iter()
                    .filter_map(|series_uid| {
                        let modality = series
                            .iter()
                            .find(|s| s.series_instance_uid == series_uid)?
                            .modality
                            .clone();
                        backend
                            .query_instances(&study.study_uid, &series_uid, &modality)
                            .map_err(|e| log::warn!("re-read of series {series_uid} failed: {e}"))
                            .ok()
                            .map(|list| (series_uid, list))
                    })
                    .collect();
                let _ = tx.send(TaskResult::StudyReloaded {
                    browser_id,
                    query_gen,
                    study,
                    series,
                    instances,
                });
            }
            ctx.request_repaint();
        });
    }
}

/// Merge a scoped answer into one tab, and move its change marks to match
/// (plan-47 §4.3, steps 3 and 4).
///
/// Split out of [`DicomBrowserApp::on_patient_reloaded`] so the mark semantics
/// of §4.3.1 can be tested against a bare `BrowserTab`, without standing up an
/// app — the same shape `apply_change_report` already uses.
///
/// `Err` is not an answer: only `Ok` is evidence of absence, and a timeout read
/// as a deletion would delete a patient's studies from the view. It therefore
/// changes nothing — not the tree, not the marks (plan-47 §5.1).
pub(in crate::app) fn apply_patient_reload(
    tab: &mut BrowserTab,
    patient_id: &str,
    study_uid: Option<&str>,
    result: Result<Vec<Patient>, BackendError>,
) -> Result<UpdateOutcome, BackendError> {
    let fresh = result?;
    let scopes = vec![ChangedScope {
        patient_id: patient_id.to_owned(),
        study_instance_uid: study_uid.map(str::to_owned),
        series_instance_uid: None,
    }];
    // The marks this reload answers, collected before the merge: they are a
    // claim about a tree state that is about to stop existing (§4.3.1).
    let answered = scoped_studies(tab, patient_id, study_uid);
    let answered_series = marked_series_under(tab, patient_id, &answered);

    let mut cursor = TreeCursor {
        patients: &mut tab.patients,
        state: &mut tab.tree_state,
        selection: &mut tab.selection,
    };
    let outcome = reconcile_scopes(&mut cursor, &scopes, fresh);
    if outcome.structural {
        // Positional indices into the patient tree, with no identity to re-key
        // by; recomputing them is the search's job.
        tab.search_marks.clear();
    }

    // Clear, then re-mark from the reconcile's own result. A mark means "this
    // node differs from what you last saw", not "the server told us something":
    // a reload that found nothing *answers* a feed mark rather than leaving it
    // standing, and one that found a change marks the real coordinates rather
    // than the feed's coarser scope.
    for uid in &answered {
        tab.changed_studies.remove(uid);
    }
    for uid in &answered_series {
        tab.changed_series.remove(uid);
    }
    if study_uid.is_none() {
        tab.changed_patients.remove(patient_id);
    }
    // Removals mark nothing: the row is gone, and marking its patient would say
    // "look inside" at a subtree where there is nothing to see. They are
    // reported in the status line only.
    for (pid, uid) in outcome.added.iter().chain(outcome.updated.iter()) {
        tab.changed_studies.insert(uid.clone());
        tab.changed_patients.insert(pid.clone());
    }
    // A study-scoped reload may have answered the patient's last marked
    // descendant without ever naming the patient row.
    drop_answered_patient_mark(tab, patient_id);
    Ok(outcome)
}

/// The patient's display name for the status line, falling back to the ID.
fn patient_label(tab: &BrowserTab, patient_id: &str) -> String {
    let name = tab
        .patients
        .iter()
        .find(|p| p.patient_id == patient_id)
        .map(|p| crate::ui::tree_view::format_person_name(&p.patient_name))
        .unwrap_or_default();
    if name.trim().is_empty() {
        format!("patient {patient_id}")
    } else {
        format!("patient {name}")
    }
}

/// The marked series that hang off these studies, so a reload can drop the
/// marks it answered without touching another patient's.
fn marked_series_under(tab: &BrowserTab, patient_id: &str, studies: &[String]) -> Vec<String> {
    let Some(patient) = tab.patients.iter().find(|p| p.patient_id == patient_id) else {
        return Vec::new();
    };
    patient
        .studies
        .iter()
        .filter(|s| studies.contains(&s.study_instance_uid))
        .flat_map(|s| s.series.iter().map(|r| r.series_instance_uid.clone()))
        .filter(|uid| tab.changed_series.contains(uid))
        .collect()
}

/// Drop a patient's mark once nothing below it is marked any more — the
/// "I have seen this" half of §4.3.1, shared with the expand gesture.
pub(in crate::app) fn drop_answered_patient_mark(tab: &mut BrowserTab, patient_id: &str) {
    let Some(patient) = tab.patients.iter().find(|p| p.patient_id == patient_id) else {
        // The row is gone; a mark on it would say "look inside" at a subtree
        // where there is nothing to see.
        tab.changed_patients.remove(patient_id);
        return;
    };
    let any_marked = patient.studies.iter().any(|s| {
        tab.changed_studies.contains(&s.study_instance_uid)
            || s.series
                .iter()
                .any(|r| tab.changed_series.contains(&r.series_instance_uid))
    });
    if !any_marked {
        tab.changed_patients.remove(patient_id);
    }
}

/// What the reload actually changed, in one sentence — the user should not have
/// to diff the tree by eye, and a removal has no row left to mark (§4.7).
fn reload_report(label: &str, outcome: &UpdateOutcome, filtered: bool, index_only: bool) -> String {
    let stale_note = if index_only {
        " Reloaded from the index — press ⟳ to rescan the folder."
    } else {
        ""
    };
    let mut parts: Vec<String> = Vec::new();
    if !outcome.added.is_empty() {
        parts.push(format!("{} added", studies(outcome.added.len())));
    }
    if !outcome.updated.is_empty() {
        parts.push(format!("{} updated", studies(outcome.updated.len())));
    }
    if !outcome.removed.is_empty() {
        parts.push(format!("{} removed", studies(outcome.removed.len())));
    }
    if parts.is_empty() {
        return format!("{} is up to date.{stale_note}", capitalized(label));
    }
    // An answer of "nothing" under an active filter says the patient no longer
    // *matches*, not that it was deleted — the next unfiltered query brings it
    // back (plan-47 §4.5).
    if outcome.added.is_empty() && outcome.updated.is_empty() && filtered {
        return format!(
            "{} no longer matches the search — {} removed from this view.{stale_note}",
            capitalized(label),
            studies(outcome.removed.len())
        );
    }
    format!("{}: {}.{stale_note}", capitalized(label), parts.join(", "))
}

fn capitalized(label: &str) -> String {
    let mut out = label.to_owned();
    if !out.is_empty() {
        out.replace_range(..1, &label[..1].to_uppercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{DicomAttribute, Series, Study};
    use crate::ui::tree_view::{TreeSelection, TreeViewState};

    fn study(uid: &str) -> Study {
        Study {
            study_instance_uid: uid.to_owned(),
            study_date: String::new(),
            study_description: String::new(),
            accession_number: String::new(),
            series: Vec::new(),
            attributes: Vec::new(),
            load_state: LoadState::NotLoaded,
        }
    }

    fn series(uid: &str) -> Series {
        Series {
            series_instance_uid: uid.to_owned(),
            series_number: String::new(),
            modality: "CT".to_owned(),
            series_description: String::new(),
            series_date: String::new(),
            series_time: String::new(),
            instances: Vec::new(),
            attributes: Vec::new(),
            number_of_series_related_instances: None,
            load_state: LoadState::NotLoaded,
        }
    }

    fn patient(id: &str, studies: &[&str]) -> Patient {
        Patient {
            patient_id: id.to_owned(),
            patient_name: format!("Doe^{id}"),
            birth_date: String::new(),
            sex: String::new(),
            studies: studies.iter().map(|u| study(u)).collect(),
            attributes: vec![DicomAttribute::new("(0010,0020)", "PatientID", id)],
        }
    }

    /// A tab whose positional side-arrays match its tree, as a live one's do.
    fn tab_with(patients: Vec<Patient>) -> BrowserTab {
        let mut tab = BrowserTab::new(1);
        tab.tree_state = TreeViewState::from_patients(&patients);
        tab.selection = TreeSelection::default();
        tab.multi_selection.clear();
        tab.patients = patients;
        tab
    }

    // -- The mark table of §4.3.1 ---------------------------------------

    #[test]
    fn an_unmarked_patient_that_gains_a_study_comes_back_marked_at_that_study() {
        let mut tab = tab_with(vec![patient("P1", &["S1"])]);

        let outcome =
            apply_patient_reload(&mut tab, "P1", None, Ok(vec![patient("P1", &["S1", "S2"])]))
                .unwrap();

        assert_eq!(outcome.added, vec![("P1".to_owned(), "S2".to_owned())]);
        // The deepest node that actually changed, ancestors included.
        assert!(tab.changed_studies.contains("S2"));
        assert!(!tab.changed_studies.contains("S1"));
        assert!(tab.changed_patients.contains("P1"));
    }

    #[test]
    fn an_unmarked_patient_that_reloads_to_nothing_stays_unmarked() {
        let mut tab = tab_with(vec![patient("P1", &["S1"])]);

        let outcome =
            apply_patient_reload(&mut tab, "P1", None, Ok(vec![patient("P1", &["S1"])])).unwrap();

        assert!(!outcome.structural);
        assert!(tab.changed_patients.is_empty());
        assert!(tab.changed_studies.is_empty());
    }

    #[test]
    fn a_feed_marked_patient_that_reloads_to_nothing_comes_back_unmarked() {
        let mut tab = tab_with(vec![patient("P1", &["S1"])]);
        tab.patients[0].studies[0].series = vec![series("R1")];
        tab.tree_state.series_open[0][0] = vec![false];
        tab.changed_patients.insert("P1".to_owned());
        tab.changed_studies.insert("S1".to_owned());
        tab.changed_series.insert("R1".to_owned());

        apply_patient_reload(&mut tab, "P1", None, Ok(vec![patient("P1", &["S1"])])).unwrap();

        // The notification has been answered, at every depth it reached.
        assert!(tab.changed_patients.is_empty());
        assert!(tab.changed_studies.is_empty());
        assert!(tab.changed_series.is_empty());
    }

    #[test]
    fn a_reload_does_not_answer_another_patients_marks() {
        let mut tab = tab_with(vec![patient("P1", &["S1"]), patient("P2", &["T1"])]);
        tab.changed_patients.insert("P2".to_owned());
        tab.changed_studies.insert("T1".to_owned());

        apply_patient_reload(&mut tab, "P1", None, Ok(vec![patient("P1", &["S1"])])).unwrap();

        assert!(tab.changed_patients.contains("P2"));
        assert!(tab.changed_studies.contains("T1"));
    }

    #[test]
    fn a_removal_marks_nothing_and_is_reported_in_the_outcome_only() {
        let mut tab = tab_with(vec![patient("P1", &["S1", "S2"])]);

        let outcome =
            apply_patient_reload(&mut tab, "P1", None, Ok(vec![patient("P1", &["S1"])])).unwrap();

        assert_eq!(outcome.removed, vec![("P1".to_owned(), "S2".to_owned())]);
        // Nothing to point at: the row is gone.
        assert!(tab.changed_patients.is_empty());
        assert!(tab.changed_studies.is_empty());
    }

    #[test]
    fn a_study_scoped_reload_drops_the_patient_mark_once_its_last_descendant_is_answered() {
        let mut tab = tab_with(vec![patient("P1", &["S1"])]);
        tab.changed_patients.insert("P1".to_owned());
        tab.changed_studies.insert("S1".to_owned());

        apply_patient_reload(&mut tab, "P1", Some("S1"), Ok(vec![patient("P1", &["S1"])])).unwrap();

        assert!(tab.changed_studies.is_empty());
        assert!(tab.changed_patients.is_empty());
    }

    #[test]
    fn a_study_scoped_reload_keeps_the_patient_mark_while_a_sibling_is_still_marked() {
        let mut tab = tab_with(vec![patient("P1", &["S1", "S2"])]);
        tab.changed_patients.insert("P1".to_owned());
        tab.changed_studies.insert("S1".to_owned());
        tab.changed_studies.insert("S2".to_owned());

        apply_patient_reload(&mut tab, "P1", Some("S1"), Ok(vec![patient("P1", &["S1"])])).unwrap();

        assert!(!tab.changed_studies.contains("S1"));
        assert!(tab.changed_studies.contains("S2"));
        assert!(tab.changed_patients.contains("P1"));
    }

    // -- Failure is not absence (§5.1) ----------------------------------

    #[test]
    fn a_failed_reload_leaves_the_tree_and_the_marks_exactly_as_they_were() {
        let mut tab = tab_with(vec![patient("P1", &["S1", "S2"])]);
        tab.changed_patients.insert("P1".to_owned());
        tab.changed_studies.insert("S1".to_owned());

        let err = apply_patient_reload(
            &mut tab,
            "P1",
            None,
            Err(BackendError("timed out".to_owned())),
        );

        assert!(err.is_err());
        assert_eq!(tab.patients[0].studies.len(), 2);
        assert!(tab.changed_patients.contains("P1"));
        assert!(tab.changed_studies.contains("S1"));
    }

    // -- What the status line says ----------------------------------------

    fn outcome_with(added: &[&str], updated: &[&str], removed: &[&str]) -> UpdateOutcome {
        let pairs = |uids: &[&str]| -> Vec<(String, String)> {
            uids.iter()
                .map(|u| ("P1".to_owned(), (*u).to_owned()))
                .collect()
        };
        UpdateOutcome {
            structural: !added.is_empty() || !removed.is_empty(),
            needs_refresh: false,
            added: pairs(added),
            updated: pairs(updated),
            removed: pairs(removed),
        }
    }

    #[test]
    fn the_report_names_what_changed() {
        let outcome = outcome_with(&["S2"], &[], &["S3"]);
        assert_eq!(
            reload_report("patient Doe", &outcome, false, false),
            "Patient Doe: 1 study added, 1 study removed."
        );
    }

    #[test]
    fn a_reload_that_found_nothing_says_so() {
        assert_eq!(
            reload_report("patient Doe", &outcome_with(&[], &[], &[]), false, false),
            "Patient Doe is up to date."
        );
    }

    #[test]
    fn a_filtered_disappearance_reads_differently_from_a_deletion() {
        let gone = outcome_with(&[], &[], &["S1"]);
        assert!(
            reload_report("patient Doe", &gone, false, false).contains("1 study removed"),
            "unfiltered: the patient is gone from the archive"
        );
        assert!(
            reload_report("patient Doe", &gone, true, false).contains("no longer matches"),
            "filtered: the patient no longer matches the search"
        );
    }

    #[test]
    fn an_index_only_filesystem_reload_says_nothing_was_rescanned() {
        let report = reload_report("patient Doe", &outcome_with(&[], &[], &[]), false, true);
        assert!(report.contains("Reloaded from the index"), "{report}");
    }
}
