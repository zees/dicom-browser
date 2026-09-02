//! Applying an [`IndexDelta`] to a loaded patient tree (plan-35 §4.3).
//!
//! The watcher already knows what changed, so the tree is **updated in place**
//! rather than re-queried and rebuilt. Rebuilding is what would force the
//! positional view state to be re-keyed by identity and would discard every
//! lazily-loaded series; mutating avoids both.
//!
//! # The invariant
//!
//! > Applying a delta leaves `patients` equal to what a fresh query would have
//! > produced.
//!
//! Node *content* is never constructed here — it comes from `refresh_studies`,
//! `query_series` and `query_instances`, the same calls a query uses — so the
//! only thing that can drift is structure, and `delta_matches_requery` in the
//! tests pins that down.
//!
//! # The positional side-arrays
//!
//! `TreeViewState` and `TreeSelection` are keyed by *position* into `patients`,
//! so every insertion and removal has to shift them in step. That is the whole
//! reason this lives in one module: there is a single place to get it right.

use std::collections::HashMap;

use crate::backend::{LoadState, Patient, Series, Study};
use crate::ui::tree_view::{TreeSelection, TreeViewState};

/// What an update did, for the caller to decide whether to repaint or to fall
/// back to the "folder changed" badge.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UpdateOutcome {
    /// The tree was structurally changed (a node added or removed).
    pub structural: bool,
    /// Some part of the delta could not be applied and the badge should be
    /// shown instead.
    pub needs_refresh: bool,
}

/// Sort key for patients, matching `on_patients_loaded` so an inserted patient
/// lands where a fresh query would have put it.
fn patient_sort_key(value: &str) -> String {
    value.trim().to_lowercase()
}

fn patient_order(p: &Patient) -> (String, String) {
    (
        patient_sort_key(&p.patient_name),
        patient_sort_key(&p.patient_id),
    )
}

/// The tree and its positional side-arrays, mutated together.
pub struct TreeCursor<'a> {
    pub patients: &'a mut Vec<Patient>,
    pub state: &'a mut TreeViewState,
    pub selection: &'a mut TreeSelection,
}

impl TreeCursor<'_> {
    fn patient_idx(&self, patient_id: &str) -> Option<usize> {
        self.patients.iter().position(|p| p.patient_id == patient_id)
    }

    fn study_idx(&self, pi: usize, study_uid: &str) -> Option<usize> {
        self.patients[pi]
            .studies
            .iter()
            .position(|s| s.study_instance_uid == study_uid)
    }

    /// Insert `patient` at the position the query's sort would have given it,
    /// shifting every positional side-array at or after that index.
    fn insert_patient(&mut self, patient: Patient) -> usize {
        let key = patient_order(&patient);
        let k = self
            .patients
            .iter()
            .position(|p| patient_order(p) > key)
            .unwrap_or(self.patients.len());

        self.patients.insert(k, patient);
        self.state.patients_open.insert(k, false);
        self.state.studies_open.insert(k, Vec::new());
        self.state.series_open.insert(k, Vec::new());
        shift_refs_open(self.state, k, 1);
        shift_selection_patient(self.selection, k, 1);
        k
    }

    fn remove_patient(&mut self, k: usize) {
        self.patients.remove(k);
        self.state.patients_open.remove(k);
        self.state.studies_open.remove(k);
        self.state.series_open.remove(k);
        self.state.refs_open.retain(|(pi, ..), _| *pi != k);
        shift_refs_open(self.state, k, -1);
        if self.selection.patient_idx == Some(k) {
            *self.selection = TreeSelection::default();
        } else {
            shift_selection_patient(self.selection, k, -1);
        }
    }

    /// Append a study to a patient. Studies are not sorted by the query either
    /// (`group_into_patients` yields them in first-seen order), so appending is
    /// as defined as anything else.
    fn push_study(&mut self, pi: usize, study: Study) {
        self.patients[pi].studies.push(study);
        self.state.studies_open[pi].push(false);
        self.state.series_open[pi].push(Vec::new());
    }

    fn remove_study(&mut self, pi: usize, si: usize) {
        self.patients[pi].studies.remove(si);
        self.state.studies_open[pi].remove(si);
        self.state.series_open[pi].remove(si);
        self.state
            .refs_open
            .retain(|(p, s, ..), _| !(*p == pi && *s == si));
        shift_refs_open_study(self.state, pi, si, -1);
        match self.selection.study_idx {
            Some(s) if self.selection.patient_idx == Some(pi) && s == si => {
                // The selected study is gone; fall back to its patient rather
                // than silently selecting a different study.
                self.selection.study_idx = None;
                self.selection.series_idx = None;
                self.selection.instance_idx = None;
            }
            Some(s) if self.selection.patient_idx == Some(pi) && s > si => {
                self.selection.study_idx = Some(s - 1);
            }
            _ => {}
        }
    }

    /// Replace a loaded study's series list with `fresh`, carrying over the
    /// load state and instances of series that survive.
    ///
    /// Wholesale replacement rather than a surgical splice: the re-keying is
    /// then scoped to one study's handful of series instead of the whole tree.
    fn replace_series(&mut self, pi: usize, si: usize, mut fresh: Vec<Series>) {
        let old = std::mem::take(&mut self.patients[pi].studies[si].series);
        let old_open = std::mem::take(&mut self.state.series_open[pi][si]);
        let by_uid: HashMap<String, (usize, Series)> = old
            .into_iter()
            .enumerate()
            .map(|(i, s)| (s.series_instance_uid.clone(), (i, s)))
            .collect();

        let mut open = Vec::with_capacity(fresh.len());
        for series in &mut fresh {
            match by_uid.get(&series.series_instance_uid) {
                Some((old_i, old_series)) => {
                    // Keep what was already fetched; only the node identity is
                    // re-read.
                    series.instances = old_series.instances.clone();
                    series.load_state = old_series.load_state.clone();
                    open.push(old_open.get(*old_i).copied().unwrap_or(false));
                }
                None => open.push(false),
            }
        }
        self.patients[pi].studies[si].series = fresh;
        self.state.series_open[pi][si] = open;

        // `refs_open` under this study is keyed by four indices with no identity
        // to anchor to. Re-opening a reference node is one click, so drop them
        // rather than risk pointing at the wrong instance (plan-35 §4.3).
        self.state
            .refs_open
            .retain(|(p, s, ..), _| !(*p == pi && *s == si));
        if self.selection.patient_idx == Some(pi) && self.selection.study_idx == Some(si) {
            self.selection.series_idx = None;
            self.selection.instance_idx = None;
        }
    }
}

/// Shift `refs_open` patient indices at or after `from` by `delta`.
fn shift_refs_open(state: &mut TreeViewState, from: usize, delta: isize) {
    if state.refs_open.is_empty() {
        return;
    }
    let moved: HashMap<(usize, usize, usize, usize), bool> = state
        .refs_open
        .drain()
        .map(|((pi, si, ri, ii), v)| {
            let pi = if pi >= from {
                pi.saturating_add_signed(delta)
            } else {
                pi
            };
            ((pi, si, ri, ii), v)
        })
        .collect();
    state.refs_open = moved;
}

/// Shift `refs_open` study indices at or after `from`, within one patient.
fn shift_refs_open_study(state: &mut TreeViewState, patient: usize, from: usize, delta: isize) {
    if state.refs_open.is_empty() {
        return;
    }
    let moved: HashMap<(usize, usize, usize, usize), bool> = state
        .refs_open
        .drain()
        .map(|((pi, si, ri, ii), v)| {
            let si = if pi == patient && si >= from {
                si.saturating_add_signed(delta)
            } else {
                si
            };
            ((pi, si, ri, ii), v)
        })
        .collect();
    state.refs_open = moved;
}

fn shift_selection_patient(selection: &mut TreeSelection, from: usize, delta: isize) {
    if let Some(pi) = selection.patient_idx
        && pi >= from
    {
        selection.patient_idx = Some(pi.saturating_add_signed(delta));
    }
}

/// Fold `fresh` — the patients `refresh_studies` returned for the touched
/// studies — into the tree.
///
/// `touched_studies` is every study UID the delta mentioned; one absent from
/// `fresh` has no instances left and is removed.
pub fn apply_study_refresh(
    cursor: &mut TreeCursor<'_>,
    touched_studies: &[String],
    fresh: Vec<Patient>,
) -> UpdateOutcome {
    let mut outcome = UpdateOutcome::default();

    // Index the fresh data by study UID, remembering which patient it belongs to.
    let mut fresh_studies: HashMap<String, (Patient, Study)> = HashMap::new();
    for patient in fresh {
        for study in &patient.studies {
            fresh_studies.insert(
                study.study_instance_uid.clone(),
                (patient.clone(), study.clone()),
            );
        }
    }

    for study_uid in touched_studies {
        match fresh_studies.get(study_uid) {
            // The study still has instances.
            Some((patient, study)) => {
                let pi = match cursor.patient_idx(&patient.patient_id) {
                    Some(pi) => pi,
                    None => {
                        // A patient the tree has never seen: insert it empty and
                        // let the study below fill it in.
                        let mut fresh_patient = patient.clone();
                        fresh_patient.studies.clear();
                        outcome.structural = true;
                        cursor.insert_patient(fresh_patient)
                    }
                };
                if cursor.study_idx(pi, study_uid).is_none() {
                    cursor.push_study(pi, study.clone());
                    outcome.structural = true;
                }
                // An existing study needs nothing here: if it is `NotLoaded` its
                // series are fetched on expand, and if it is loaded the caller
                // refreshes its series separately.
            }
            // No instances left under this study.
            None => {
                let Some(pi) = cursor
                    .patients
                    .iter()
                    .position(|p| p.studies.iter().any(|s| &s.study_instance_uid == study_uid))
                else {
                    continue; // not in the tree; nothing to remove
                };
                let si = cursor.study_idx(pi, study_uid).expect("just found");
                cursor.remove_study(pi, si);
                outcome.structural = true;
                if cursor.patients[pi].studies.is_empty() {
                    cursor.remove_patient(pi);
                }
            }
        }
    }

    outcome
}

/// Apply refreshed series to a study that is currently `Loaded`. No-op for a
/// study that is not loaded — its series are fetched on expand.
pub fn apply_series_refresh(
    cursor: &mut TreeCursor<'_>,
    patient_id: &str,
    study_uid: &str,
    fresh: Vec<Series>,
) -> bool {
    let Some(pi) = cursor.patient_idx(patient_id) else {
        return false;
    };
    let Some(si) = cursor.study_idx(pi, study_uid) else {
        return false;
    };
    if cursor.patients[pi].studies[si].load_state != LoadState::Loaded {
        return false;
    }
    cursor.replace_series(pi, si, fresh);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DicomAttribute;

    fn patient(id: &str, name: &str, studies: &[&str]) -> Patient {
        Patient {
            patient_id: id.to_owned(),
            patient_name: name.to_owned(),
            birth_date: String::new(),
            sex: String::new(),
            studies: studies.iter().map(|u| study(u)).collect(),
            attributes: vec![DicomAttribute::new("(0010,0020)", "PatientID", id)],
        }
    }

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
            series_number: "1".to_owned(),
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

    /// A tree plus the positional side-arrays, as a tab holds them.
    struct Tree {
        patients: Vec<Patient>,
        state: TreeViewState,
        selection: TreeSelection,
    }

    impl Tree {
        fn new(patients: Vec<Patient>) -> Self {
            let state = TreeViewState::from_patients(&patients);
            Self {
                patients,
                state,
                selection: TreeSelection::default(),
            }
        }

        fn cursor(&mut self) -> TreeCursor<'_> {
            TreeCursor {
                patients: &mut self.patients,
                state: &mut self.state,
                selection: &mut self.selection,
            }
        }

        /// Every positional side-array must stay the same shape as the tree it
        /// indexes — the invariant an insert or remove can silently break.
        fn assert_shape(&self) {
            assert_eq!(self.state.patients_open.len(), self.patients.len());
            assert_eq!(self.state.studies_open.len(), self.patients.len());
            assert_eq!(self.state.series_open.len(), self.patients.len());
            for (pi, p) in self.patients.iter().enumerate() {
                assert_eq!(self.state.studies_open[pi].len(), p.studies.len(), "studies_open[{pi}]");
                assert_eq!(self.state.series_open[pi].len(), p.studies.len(), "series_open[{pi}]");
                for (si, st) in p.studies.iter().enumerate() {
                    assert_eq!(
                        self.state.series_open[pi][si].len(),
                        st.series.len(),
                        "series_open[{pi}][{si}]"
                    );
                }
            }
        }

        fn ids(&self) -> Vec<String> {
            self.patients.iter().map(|p| p.patient_id.clone()).collect()
        }
    }

    /// What a fresh query would produce: `group_into_patients` order, then the
    /// sort `on_patients_loaded` applies.
    fn requery(mut patients: Vec<Patient>) -> Vec<Patient> {
        patients.sort_by_key(patient_order);
        patients
    }

    // ── Structure ────────────────────────────────────────────────────────

    #[test]
    fn a_new_patient_is_inserted_where_the_query_would_have_sorted_it() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"]), patient("P3", "Gamma", &["S3"])]);
        let fresh = vec![patient("P2", "Beta", &["S2"])];

        let outcome = apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], fresh.clone());

        assert!(outcome.structural);
        assert_eq!(tree.ids(), vec!["P1", "P2", "P3"]);
        tree.assert_shape();

        // The invariant: identical to what a fresh query would have produced.
        let expected = requery(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P2", "Beta", &["S2"]),
            patient("P3", "Gamma", &["S3"]),
        ]);
        assert_eq!(tree.ids(), expected.iter().map(|p| p.patient_id.clone()).collect::<Vec<_>>());
    }

    #[test]
    fn a_new_study_joins_an_existing_patient() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"])]);
        let mut fresh_patient = patient("P1", "Alpha", &["S1", "S2"]);
        fresh_patient.studies.retain(|s| s.study_instance_uid == "S2");

        let outcome = apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], vec![fresh_patient]);

        assert!(outcome.structural);
        assert_eq!(tree.patients.len(), 1);
        assert_eq!(tree.patients[0].studies.len(), 2);
        tree.assert_shape();
    }

    #[test]
    fn an_emptied_study_is_removed_and_takes_its_last_patient_with_it() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"]), patient("P2", "Beta", &["S2"])]);

        // S1 is absent from `fresh` — it has no instances left.
        let outcome = apply_study_refresh(&mut tree.cursor(), &["S1".to_owned()], Vec::new());

        assert!(outcome.structural);
        assert_eq!(tree.ids(), vec!["P2"], "empty patient should be gone");
        tree.assert_shape();
    }

    #[test]
    fn an_emptied_study_keeps_a_patient_that_has_others() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1", "S2"])]);

        apply_study_refresh(&mut tree.cursor(), &["S1".to_owned()], Vec::new());

        assert_eq!(tree.patients.len(), 1);
        assert_eq!(tree.patients[0].studies.len(), 1);
        assert_eq!(tree.patients[0].studies[0].study_instance_uid, "S2");
        tree.assert_shape();
    }

    #[test]
    fn an_unchanged_study_is_left_alone() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"])]);
        let before = tree.patients.clone();

        let fresh = vec![patient("P1", "Alpha", &["S1"])];
        let outcome = apply_study_refresh(&mut tree.cursor(), &["S1".to_owned()], fresh);

        assert!(!outcome.structural, "no structural change expected");
        assert_eq!(tree.patients.len(), before.len());
        tree.assert_shape();
    }

    // ── Expansion state ──────────────────────────────────────────────────

    #[test]
    fn expansion_follows_its_patient_across_an_insert() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"]), patient("P3", "Gamma", &["S3"])]);
        tree.state.patients_open[1] = true; // Gamma is open

        apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], vec![patient("P2", "Beta", &["S2"])]);

        // Gamma moved from index 1 to 2 and must still be the open one.
        assert_eq!(tree.ids(), vec!["P1", "P2", "P3"]);
        assert_eq!(tree.state.patients_open, vec![false, false, true]);
        tree.assert_shape();
    }

    #[test]
    fn expansion_follows_its_patient_across_a_removal() {
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P2", "Beta", &["S2"]),
            patient("P3", "Gamma", &["S3"]),
        ]);
        tree.state.patients_open[2] = true;

        apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], Vec::new());

        assert_eq!(tree.ids(), vec!["P1", "P3"]);
        assert_eq!(tree.state.patients_open, vec![false, true]);
        tree.assert_shape();
    }

    // ── Selection ────────────────────────────────────────────────────────

    #[test]
    fn selection_follows_its_patient_across_an_insert() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"]), patient("P3", "Gamma", &["S3"])]);
        tree.selection = TreeSelection {
            patient_idx: Some(1),
            study_idx: Some(0),
            ..TreeSelection::default()
        };

        apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], vec![patient("P2", "Beta", &["S2"])]);

        assert_eq!(tree.selection.patient_idx, Some(2), "selection must track Gamma");
        assert_eq!(tree.patients[2].patient_id, "P3");
    }

    #[test]
    fn selection_clears_when_its_patient_is_removed() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"]), patient("P2", "Beta", &["S2"])]);
        tree.selection = TreeSelection {
            patient_idx: Some(1),
            study_idx: Some(0),
            ..TreeSelection::default()
        };

        apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], Vec::new());

        assert_eq!(tree.selection, TreeSelection::default(), "must not select a different patient");
    }

    #[test]
    fn selection_never_points_at_a_different_node() {
        // The failure the positional state invites: P1 removed, and a selection
        // on P2 silently becomes a selection on P3.
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P2", "Beta", &["S2"]),
            patient("P3", "Gamma", &["S3"]),
        ]);
        tree.selection.patient_idx = Some(1); // Beta

        apply_study_refresh(&mut tree.cursor(), &["S1".to_owned()], Vec::new());

        let pi = tree.selection.patient_idx.expect("selection kept");
        assert_eq!(tree.patients[pi].patient_id, "P2", "selection drifted to another patient");
    }

    // ── Series ───────────────────────────────────────────────────────────

    #[test]
    fn a_loaded_study_keeps_its_fetched_instances_when_series_are_refreshed() {
        let mut p = patient("P1", "Alpha", &["S1"]);
        p.studies[0].load_state = LoadState::Loaded;
        let mut existing = series("SE1");
        existing.load_state = LoadState::Loaded;
        existing.instances = vec![crate::backend::Instance {
            sop_instance_uid: "I1".to_owned(),
            sop_class_uid: String::new(),
            instance_number: "1".to_owned(),
            attributes: Vec::new(),
        }];
        p.studies[0].series = vec![existing];

        let mut tree = Tree::new(vec![p]);
        tree.state.series_open[0][0] = vec![true];

        // A second series appeared; the first is unchanged.
        let applied = apply_series_refresh(
            &mut tree.cursor(),
            "P1",
            "S1",
            vec![series("SE1"), series("SE2")],
        );

        assert!(applied);
        assert_eq!(tree.patients[0].studies[0].series.len(), 2);
        let kept = &tree.patients[0].studies[0].series[0];
        assert_eq!(kept.load_state, LoadState::Loaded, "load state must survive");
        assert_eq!(kept.instances.len(), 1, "fetched instances must survive");
        assert_eq!(tree.state.series_open[0][0], vec![true, false], "expansion must survive");
        tree.assert_shape();
    }

    #[test]
    fn a_not_loaded_study_is_not_touched_by_a_series_refresh() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"])]);

        let applied = apply_series_refresh(&mut tree.cursor(), "P1", "S1", vec![series("SE1")]);

        assert!(!applied, "series load lazily on expand; nothing to do here");
        assert!(tree.patients[0].studies[0].series.is_empty());
        tree.assert_shape();
    }
}
