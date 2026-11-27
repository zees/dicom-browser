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
//!
//! The same machinery merges a streaming top-level query's partial results
//! into the tree while it runs, and reconciles the tree with the final result
//! when it completes (plan-45).

use std::collections::HashMap;

use crate::backend::watch::ChangedScope;
use crate::backend::{LoadState, Patient, Series, Study};
use crate::ui::tree_view::{TreeSelection, TreeViewState};

/// What an update did, for the caller to decide whether to repaint or to fall
/// back to the "folder changed" badge.
///
/// The three study lists are what a scoped reload marks and reports from
/// (plan-47 §4.3.1): the marking is driven by the merge's own result rather
/// than by a second comparison free to disagree with it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UpdateOutcome {
    /// The tree was structurally changed (a node added or removed).
    pub structural: bool,
    /// Some part of the delta could not be applied and the badge should be
    /// shown instead.
    pub needs_refresh: bool,
    /// Studies the update added, as `(patient_id, study_uid)`.
    pub added: Vec<(String, String)>,
    /// Studies whose query-level fields the update changed.
    pub updated: Vec<(String, String)>,
    /// Studies the update removed. A removed row cannot be marked — there is
    /// nothing left to point at — so these are reported in the status line
    /// only (plan-47 §4.3.1).
    pub removed: Vec<(String, String)>,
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

/// Identity of a study node, carried by async results in place of `(pi, si)`
/// (plan-45 §3.1).
///
/// A worker can run for seconds while the tree gains or loses patients above
/// its node, so a position captured when it started names a different study —
/// or none — by the time its result lands. The handler resolves the key against
/// the tree as it is *then*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudyKey {
    pub patient_id: String,
    pub study_uid: String,
}

impl StudyKey {
    /// The key of the study at `(pi, si)`; `None` when there is none there.
    pub fn of(patients: &[Patient], pi: usize, si: usize) -> Option<Self> {
        let patient = patients.get(pi)?;
        Some(Self {
            patient_id: patient.patient_id.clone(),
            study_uid: patient.studies.get(si)?.study_instance_uid.clone(),
        })
    }

    /// Current position of the study, if it is still in the tree.
    ///
    /// Scans every patient with a matching ID rather than stopping at the first:
    /// IDs are not unique in the wild (empty IDs, archives that group by name),
    /// and the study UID is what disambiguates.
    pub fn resolve(&self, patients: &[Patient]) -> Option<(usize, usize)> {
        patients
            .iter()
            .enumerate()
            .filter(|(_, p)| p.patient_id == self.patient_id)
            .find_map(|(pi, p)| {
                p.studies
                    .iter()
                    .position(|s| s.study_instance_uid == self.study_uid)
                    .map(|si| (pi, si))
            })
    }

    /// Current position of one of this study's series.
    pub fn resolve_series(
        &self,
        patients: &[Patient],
        series_uid: &str,
    ) -> Option<(usize, usize, usize)> {
        let (pi, si) = self.resolve(patients)?;
        let ri = patients[pi].studies[si]
            .series
            .iter()
            .position(|s| s.series_instance_uid == series_uid)?;
        Some((pi, si, ri))
    }
}

/// The tree and its positional side-arrays, mutated together.
pub struct TreeCursor<'a> {
    pub patients: &'a mut Vec<Patient>,
    pub state: &'a mut TreeViewState,
    pub selection: &'a mut TreeSelection,
}

impl TreeCursor<'_> {
    fn patient_idx(&self, patient_id: &str) -> Option<usize> {
        self.patients
            .iter()
            .position(|p| p.patient_id == patient_id)
    }

    fn study_idx(&self, pi: usize, study_uid: &str) -> Option<usize> {
        self.patients[pi]
            .studies
            .iter()
            .position(|s| s.study_instance_uid == study_uid)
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
    fn push_study(&mut self, pi: usize, mut study: Study) {
        // `series_open` gets an empty row below, so the study must arrive
        // without series or the side-arrays fall out of shape.
        study.series.clear();
        study.load_state = LoadState::NotLoaded;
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

/// Merge patients and studies into the tree by identity (plan-45 §3.4).
///
/// Unknown patients are inserted where the query's sort would put them, unknown
/// studies are appended to their patient, and known studies have their
/// study-level fields refreshed in place — never their series, load state or
/// expansion, which belong to the user's browsing, not to the query.
///
/// `incoming` may repeat patients and studies, within itself and against the
/// tree; merging the same batch twice is a no-op. That is the contract a
/// streaming query's partial results are delivered under.
///
/// New patients are merged in as one sorted pass rather than one insert each:
/// a C-FIND can return ten thousand studies, and per-insert shifting of every
/// side-array would make a streamed query quadratic.
pub fn merge_patients(cursor: &mut TreeCursor<'_>, incoming: Vec<Patient>) -> UpdateOutcome {
    let mut outcome = UpdateOutcome::default();

    // First patient per ID, matching `TreeCursor::patient_idx`.
    let mut existing: HashMap<String, usize> = HashMap::new();
    for (pi, p) in cursor.patients.iter().enumerate() {
        existing.entry(p.patient_id.clone()).or_insert(pi);
    }

    let mut fresh: Vec<Patient> = Vec::new();
    let mut fresh_idx: HashMap<String, usize> = HashMap::new();
    for mut patient in incoming {
        let studies = std::mem::take(&mut patient.studies);
        if let Some(&pi) = existing.get(&patient.patient_id) {
            for study in studies {
                let uid = study.study_instance_uid.clone();
                match cursor.study_idx(pi, &uid) {
                    Some(si) => {
                        if refresh_study_fields(&mut cursor.patients[pi].studies[si], study) {
                            outcome.updated.push((patient.patient_id.clone(), uid));
                        }
                    }
                    None => {
                        cursor.push_study(pi, study);
                        outcome.added.push((patient.patient_id.clone(), uid));
                        outcome.structural = true;
                    }
                }
            }
            continue;
        }
        let fi = *fresh_idx
            .entry(patient.patient_id.clone())
            .or_insert_with(|| {
                fresh.push(patient);
                fresh.len() - 1
            });
        for mut study in studies {
            let target = &mut fresh[fi].studies;
            match target
                .iter_mut()
                .find(|s| s.study_instance_uid == study.study_instance_uid)
            {
                Some(known) => {
                    refresh_study_fields(known, study);
                }
                None => {
                    study.series.clear();
                    study.load_state = LoadState::NotLoaded;
                    target.push(study);
                }
            }
        }
    }

    if !fresh.is_empty() {
        outcome.structural = true;
        for patient in &fresh {
            for study in &patient.studies {
                outcome
                    .added
                    .push((patient.patient_id.clone(), study.study_instance_uid.clone()));
            }
        }
        insert_patients_sorted(cursor, fresh);
    }
    outcome
}

/// Make the tree match `result` — the complete answer of the query whose
/// partials were merged while it ran (plan-45 §3.4).
///
/// Merges `result` in, then removes every study it does not contain and every
/// patient left without studies. Expansion, selection and loaded series of
/// everything that survives are kept, which is the point: the user may have
/// been browsing the partial tree for minutes.
pub fn reconcile_patients(cursor: &mut TreeCursor<'_>, result: Vec<Patient>) -> UpdateOutcome {
    let keep = keep_set(&result);
    let mut outcome = merge_patients(cursor, result);
    // Every patient takes part: a complete answer describes the whole tree.
    let targets: Vec<usize> = (0..cursor.patients.len()).rev().collect();
    remove_absent_studies(cursor, &targets, &keep, &|_, _| true, &mut outcome);
    outcome
}

/// Reconcile the tree with `fresh`, but only inside `scopes` — the coordinates
/// something named and a targeted query then re-read (plan-47 §4.4). A scope
/// with `study_instance_uid: None` covers the whole patient; with it set, only
/// that study. Nodes outside every scope are untouched.
///
/// This is `merge_patients` followed by [`reconcile_patients`]' removal body
/// with the keep set intersected against the scopes; the two share that body
/// rather than being copy-paste siblings. `fresh` is narrowed to the scopes
/// first, so a backend that over-answers a narrow query cannot widen what is
/// touched.
pub fn reconcile_scopes(
    cursor: &mut TreeCursor<'_>,
    scopes: &[ChangedScope],
    mut fresh: Vec<Patient>,
) -> UpdateOutcome {
    for patient in &mut fresh {
        let patient_id = patient.patient_id.clone();
        patient
            .studies
            .retain(|s| scope_covers_study(scopes, &patient_id, &s.study_instance_uid));
    }
    fresh.retain(|p| !p.studies.is_empty());
    let keep = keep_set(&fresh);

    // The removal targets are resolved *before* the merge, and only the first
    // row per patient ID takes part: `merge_patients` folds into the first row
    // with a given ID, so a second row carrying the same ID would otherwise be
    // emptied by an answer that never described it (plan-47 §5.5).
    let mut targets: Vec<usize> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (pi, p) in cursor.patients.iter().enumerate() {
        if scope_covers_patient(scopes, &p.patient_id) && seen.insert(p.patient_id.clone()) {
            targets.push(pi);
        }
    }
    targets.reverse(); // back to front, so removals do not shift what is left

    let mut outcome = merge_patients(cursor, fresh);
    remove_absent_studies(
        cursor,
        &targets,
        &keep,
        &|patient_id, study_uid| scope_covers_study(scopes, patient_id, study_uid),
        &mut outcome,
    );
    outcome
}

/// Does any scope name this patient?
fn scope_covers_patient(scopes: &[ChangedScope], patient_id: &str) -> bool {
    scopes.iter().any(|s| s.patient_id == patient_id)
}

/// Does any scope cover this study — either as the whole patient, or by naming
/// the study itself?
fn scope_covers_study(scopes: &[ChangedScope], patient_id: &str, study_uid: &str) -> bool {
    scopes.iter().any(|s| {
        s.patient_id == patient_id
            && s.study_instance_uid
                .as_ref()
                .is_none_or(|uid| uid == study_uid)
    })
}

/// `(patient_id, study_uid)` of everything a fresh answer contains.
fn keep_set(fresh: &[Patient]) -> std::collections::HashSet<(String, String)> {
    fresh
        .iter()
        .flat_map(|p| {
            p.studies
                .iter()
                .map(|s| (p.patient_id.clone(), s.study_instance_uid.clone()))
        })
        .collect()
}

/// Remove, inside `targets`, every study the fresh answer did not contain, and
/// then every patient it left without studies.
///
/// `targets` is patient indices in **descending** order, so a removal never
/// shifts one still to be visited. `covers` limits the removal to what the
/// answer had the authority to describe: a study outside it was not re-asked,
/// so its absence is not evidence.
fn remove_absent_studies(
    cursor: &mut TreeCursor<'_>,
    targets: &[usize],
    keep: &std::collections::HashSet<(String, String)>,
    covers: &dyn Fn(&str, &str) -> bool,
    outcome: &mut UpdateOutcome,
) {
    for &pi in targets {
        for si in (0..cursor.patients[pi].studies.len()).rev() {
            let key = (
                cursor.patients[pi].patient_id.clone(),
                cursor.patients[pi].studies[si].study_instance_uid.clone(),
            );
            if keep.contains(&key) || !covers(&key.0, &key.1) {
                continue;
            }
            cursor.remove_study(pi, si);
            outcome.removed.push(key);
            outcome.structural = true;
        }
        if cursor.patients[pi].studies.is_empty() {
            cursor.remove_patient(pi);
            outcome.structural = true;
        }
    }
}

/// Take a study's query-level fields from `fresh`, leaving what the user's
/// browsing produced (series, load state) alone. Returns whether any of them
/// actually differed — a scoped reload marks from that, so re-reading a study
/// nothing changed about must not look like news (plan-47 §4.3.1).
fn refresh_study_fields(study: &mut Study, fresh: Study) -> bool {
    let changed = study.study_date != fresh.study_date
        || study.study_description != fresh.study_description
        || study.accession_number != fresh.accession_number
        || study.attributes != fresh.attributes;
    study.study_date = fresh.study_date;
    study.study_description = fresh.study_description;
    study.accession_number = fresh.accession_number;
    study.attributes = fresh.attributes;
    changed
}

/// Merge `fresh` (patients the tree does not have) into the sorted tree in one
/// pass, re-keying every positional side-array through the old → new index map.
fn insert_patients_sorted(cursor: &mut TreeCursor<'_>, mut fresh: Vec<Patient>) {
    fresh.sort_by_cached_key(patient_order);
    let fresh_keys: Vec<(String, String)> = fresh.iter().map(patient_order).collect();

    let old = std::mem::take(cursor.patients);
    let old_keys: Vec<(String, String)> = old.iter().map(patient_order).collect();
    let mut old_open = std::mem::take(&mut cursor.state.patients_open).into_iter();
    let mut old_studies_open = std::mem::take(&mut cursor.state.studies_open).into_iter();
    let mut old_series_open = std::mem::take(&mut cursor.state.series_open).into_iter();

    let total = old.len() + fresh.len();
    let mut patients = Vec::with_capacity(total);
    let mut patients_open = Vec::with_capacity(total);
    let mut studies_open = Vec::with_capacity(total);
    let mut series_open = Vec::with_capacity(total);
    let mut new_index_of_old = Vec::with_capacity(old.len());

    let mut old_iter = old.into_iter().zip(old_keys).peekable();
    let mut fresh_iter = fresh.into_iter().zip(fresh_keys).peekable();
    loop {
        // An existing patient goes first on a tie, as `insert_patient` places a
        // new one after every equal key.
        let take_fresh = match (old_iter.peek(), fresh_iter.peek()) {
            (None, None) => break,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (Some((_, ok)), Some((_, fk))) => fk < ok,
        };
        if take_fresh {
            let (p, _) = fresh_iter.next().expect("peeked");
            studies_open.push(vec![false; p.studies.len()]);
            series_open.push(vec![Vec::new(); p.studies.len()]);
            patients_open.push(false);
            patients.push(p);
        } else {
            let (p, _) = old_iter.next().expect("peeked");
            new_index_of_old.push(patients.len());
            patients_open.push(old_open.next().unwrap_or(false));
            studies_open.push(old_studies_open.next().unwrap_or_default());
            series_open.push(old_series_open.next().unwrap_or_default());
            patients.push(p);
        }
    }

    *cursor.patients = patients;
    cursor.state.patients_open = patients_open;
    cursor.state.studies_open = studies_open;
    cursor.state.series_open = series_open;
    if !cursor.state.refs_open.is_empty() {
        cursor.state.refs_open = cursor
            .state
            .refs_open
            .drain()
            .map(|((pi, si, ri, ii), v)| ((new_index_of_old[pi], si, ri, ii), v))
            .collect();
    }
    if let Some(pi) = cursor.selection.patient_idx {
        cursor.selection.patient_idx = Some(new_index_of_old[pi]);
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
    mut fresh: Vec<Patient>,
) -> UpdateOutcome {
    // Only the touched studies take part; anything else `fresh` carries is not
    // this delta's to add.
    let touched: std::collections::HashSet<&str> =
        touched_studies.iter().map(String::as_str).collect();
    for patient in &mut fresh {
        patient
            .studies
            .retain(|s| touched.contains(s.study_instance_uid.as_str()));
    }
    fresh.retain(|p| !p.studies.is_empty());
    let still_present: std::collections::HashSet<String> = fresh
        .iter()
        .flat_map(|p| p.studies.iter().map(|s| s.study_instance_uid.clone()))
        .collect();

    let mut outcome = merge_patients(cursor, fresh);

    // A touched study absent from `fresh` has no instances left.
    for study_uid in touched_studies {
        if still_present.contains(study_uid) {
            continue;
        }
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

    outcome
}

/// Apply a re-read of a loaded study (plan-45 §3.5): its series list, and the
/// instance lists of series that had them. Expansion of surviving series is
/// kept. No-op when the study is gone or not `Loaded`.
pub fn apply_study_reload(
    cursor: &mut TreeCursor<'_>,
    study: &StudyKey,
    series: Vec<Series>,
    instances: Vec<(String, Vec<crate::backend::Instance>)>,
) -> bool {
    let Some((pi, si)) = study.resolve(cursor.patients) else {
        return false;
    };
    if cursor.patients[pi].studies[si].load_state != LoadState::Loaded {
        return false;
    }
    cursor.replace_series(pi, si, series);
    for (series_uid, mut list) in instances {
        let Some(s) = cursor.patients[pi].studies[si]
            .series
            .iter_mut()
            .find(|s| s.series_instance_uid == series_uid)
        else {
            continue; // the series itself is gone
        };
        crate::backend::sort_instances(&mut list, &s.modality);
        s.instances = list;
        s.load_state = LoadState::Loaded;
    }
    true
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
                assert_eq!(
                    self.state.studies_open[pi].len(),
                    p.studies.len(),
                    "studies_open[{pi}]"
                );
                assert_eq!(
                    self.state.series_open[pi].len(),
                    p.studies.len(),
                    "series_open[{pi}]"
                );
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
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P3", "Gamma", &["S3"]),
        ]);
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
        assert_eq!(
            tree.ids(),
            expected
                .iter()
                .map(|p| p.patient_id.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_new_study_joins_an_existing_patient() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"])]);
        let mut fresh_patient = patient("P1", "Alpha", &["S1", "S2"]);
        fresh_patient
            .studies
            .retain(|s| s.study_instance_uid == "S2");

        let outcome =
            apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], vec![fresh_patient]);

        assert!(outcome.structural);
        assert_eq!(tree.patients.len(), 1);
        assert_eq!(tree.patients[0].studies.len(), 2);
        tree.assert_shape();
    }

    #[test]
    fn an_emptied_study_is_removed_and_takes_its_last_patient_with_it() {
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P2", "Beta", &["S2"]),
        ]);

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
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P3", "Gamma", &["S3"]),
        ]);
        tree.state.patients_open[1] = true; // Gamma is open

        apply_study_refresh(
            &mut tree.cursor(),
            &["S2".to_owned()],
            vec![patient("P2", "Beta", &["S2"])],
        );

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
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P3", "Gamma", &["S3"]),
        ]);
        tree.selection = TreeSelection {
            patient_idx: Some(1),
            study_idx: Some(0),
            ..TreeSelection::default()
        };

        apply_study_refresh(
            &mut tree.cursor(),
            &["S2".to_owned()],
            vec![patient("P2", "Beta", &["S2"])],
        );

        assert_eq!(
            tree.selection.patient_idx,
            Some(2),
            "selection must track Gamma"
        );
        assert_eq!(tree.patients[2].patient_id, "P3");
    }

    #[test]
    fn selection_clears_when_its_patient_is_removed() {
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P2", "Beta", &["S2"]),
        ]);
        tree.selection = TreeSelection {
            patient_idx: Some(1),
            study_idx: Some(0),
            ..TreeSelection::default()
        };

        apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], Vec::new());

        assert_eq!(
            tree.selection,
            TreeSelection::default(),
            "must not select a different patient"
        );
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
        assert_eq!(
            tree.patients[pi].patient_id, "P2",
            "selection drifted to another patient"
        );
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
        assert_eq!(
            kept.load_state,
            LoadState::Loaded,
            "load state must survive"
        );
        assert_eq!(kept.instances.len(), 1, "fetched instances must survive");
        assert_eq!(
            tree.state.series_open[0][0],
            vec![true, false],
            "expansion must survive"
        );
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

    // ── Streaming merge (plan-45) ────────────────────────────────────────

    fn study_uids(tree: &Tree) -> Vec<(String, Vec<String>)> {
        tree.patients
            .iter()
            .map(|p| {
                (
                    p.patient_id.clone(),
                    p.studies
                        .iter()
                        .map(|s| s.study_instance_uid.clone())
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn merge_inserts_patients_sorted_into_an_empty_tree() {
        let mut tree = Tree::new(Vec::new());
        let outcome = merge_patients(
            &mut tree.cursor(),
            vec![
                patient("P3", "Gamma", &["S3"]),
                patient("P1", "Alpha", &["S1"]),
                patient("P2", "Beta", &["S2"]),
            ],
        );
        assert!(outcome.structural);
        assert_eq!(tree.ids(), vec!["P1", "P2", "P3"]);
        tree.assert_shape();
    }

    #[test]
    fn merge_is_idempotent() {
        let batch = vec![
            patient("P1", "Alpha", &["S1", "S2"]),
            patient("P2", "Beta", &["S3"]),
        ];
        let mut tree = Tree::new(Vec::new());
        merge_patients(&mut tree.cursor(), batch.clone());
        let before = study_uids(&tree);

        let outcome = merge_patients(&mut tree.cursor(), batch);

        assert!(
            !outcome.structural,
            "the same batch twice must change nothing"
        );
        assert_eq!(study_uids(&tree), before);
        tree.assert_shape();
    }

    #[test]
    fn merge_adds_a_study_to_a_known_patient_and_dedupes_within_a_batch() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"])]);
        // P1 twice in one batch (C-FIND responses are not grouped), plus a
        // repeat of a study the tree already has.
        merge_patients(
            &mut tree.cursor(),
            vec![
                patient("P1", "Alpha", &["S2"]),
                patient("P1", "Alpha", &["S1", "S3"]),
            ],
        );
        assert_eq!(
            study_uids(&tree),
            vec![(
                "P1".to_owned(),
                vec!["S1".to_owned(), "S2".to_owned(), "S3".to_owned()]
            )]
        );
        tree.assert_shape();
    }

    #[test]
    fn merge_keeps_expansion_selection_and_loaded_series_across_inserts() {
        let mut gamma = patient("P3", "Gamma", &["S3"]);
        gamma.studies[0].load_state = LoadState::Loaded;
        gamma.studies[0].series = vec![series("SE1")];
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"]), gamma]);
        tree.state.patients_open[1] = true;
        tree.state.studies_open[1][0] = true;
        tree.state.series_open[1][0] = vec![true];
        tree.state.refs_open.insert((1, 0, 0, 0), true);
        tree.selection = TreeSelection {
            patient_idx: Some(1),
            study_idx: Some(0),
            series_idx: Some(0),
            instance_idx: None,
        };

        // Beta and Aardvark sort before Gamma, Zeta after it.
        merge_patients(
            &mut tree.cursor(),
            vec![
                patient("P2", "Beta", &["S2"]),
                patient("P0", "Aardvark", &["S0"]),
                patient("P9", "Zeta", &["S9"]),
            ],
        );

        assert_eq!(tree.ids(), vec!["P0", "P1", "P2", "P3", "P9"]);
        assert_eq!(
            tree.state.patients_open,
            vec![false, false, false, true, false]
        );
        assert_eq!(tree.state.studies_open[3], vec![true]);
        assert_eq!(tree.state.series_open[3][0], vec![true]);
        assert!(tree.state.refs_open.contains_key(&(3, 0, 0, 0)));
        assert_eq!(
            tree.selection.patient_idx,
            Some(3),
            "selection must follow Gamma"
        );
        let study = &tree.patients[3].studies[0];
        assert_eq!(
            study.load_state,
            LoadState::Loaded,
            "a merge must not reset a loaded study"
        );
        assert_eq!(study.series.len(), 1);
        tree.assert_shape();
    }

    #[test]
    fn merge_refreshes_study_fields_but_not_series() {
        let mut p = patient("P1", "Alpha", &["S1"]);
        p.studies[0].load_state = LoadState::Loaded;
        p.studies[0].series = vec![series("SE1")];
        let mut tree = Tree::new(vec![p]);

        let mut fresh = patient("P1", "Alpha", &["S1"]);
        fresh.studies[0].study_description = "CT Thorax".to_owned();
        merge_patients(&mut tree.cursor(), vec![fresh]);

        let study = &tree.patients[0].studies[0];
        assert_eq!(study.study_description, "CT Thorax");
        assert_eq!(study.series.len(), 1);
        assert_eq!(study.load_state, LoadState::Loaded);
    }

    #[test]
    fn reconcile_removes_what_the_final_result_lacks() {
        // The warm filesystem snapshot showed S2, but the scan found it gone.
        let mut tree = Tree::new(Vec::new());
        merge_patients(
            &mut tree.cursor(),
            vec![
                patient("P1", "Alpha", &["S1", "S2"]),
                patient("P2", "Beta", &["S3"]),
            ],
        );
        tree.state.patients_open[1] = true;

        let outcome = reconcile_patients(
            &mut tree.cursor(),
            vec![
                patient("P1", "Alpha", &["S1"]),
                patient("P3", "Gamma", &["S4"]),
            ],
        );

        assert!(outcome.structural);
        assert_eq!(
            study_uids(&tree),
            vec![
                ("P1".to_owned(), vec!["S1".to_owned()]),
                ("P3".to_owned(), vec!["S4".to_owned()]),
            ]
        );
        assert_eq!(
            tree.state.patients_open,
            vec![false, false],
            "Beta's open state leaves with it"
        );
        tree.assert_shape();
    }

    #[test]
    fn partial_batches_then_reconcile_equal_a_fresh_query() {
        let result = vec![
            patient("P4", "delta", &["S7"]),
            patient("P1", "Alpha", &["S1", "S2"]),
            patient("P3", "Gamma", &["S5", "S6"]),
            patient("P2", "beta", &["S3", "S4"]),
            patient("P5", "", &["S8"]),
        ];
        // Every study as its own single-study patient, as C-FIND delivers them,
        // split into batches of every size.
        let singles: Vec<Patient> = result
            .iter()
            .flat_map(|p| {
                p.studies.iter().map(|s| {
                    let mut one = p.clone();
                    one.studies = vec![s.clone()];
                    one
                })
            })
            .collect();
        let expected = study_uids(&Tree::new(requery(result.clone())));

        for size in 1..=singles.len() {
            let mut tree = Tree::new(Vec::new());
            for chunk in singles.chunks(size) {
                merge_patients(&mut tree.cursor(), chunk.to_vec());
                tree.assert_shape();
            }
            reconcile_patients(&mut tree.cursor(), result.clone());
            tree.assert_shape();
            assert_eq!(study_uids(&tree), expected, "batch size {size}");
        }
    }

    #[test]
    fn study_key_follows_its_study_across_an_insert() {
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P3", "Gamma", &["S3", "S4"]),
        ]);
        let key = StudyKey::of(&tree.patients, 1, 1).unwrap();
        assert_eq!(key.resolve(&tree.patients), Some((1, 1)));

        merge_patients(&mut tree.cursor(), vec![patient("P2", "Beta", &["S2"])]);

        assert_eq!(
            key.resolve(&tree.patients),
            Some((2, 1)),
            "S4 moved with Gamma"
        );
    }

    #[test]
    fn study_key_resolves_to_nothing_once_its_study_is_gone() {
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P2", "Beta", &["S2"]),
        ]);
        let key = StudyKey::of(&tree.patients, 1, 0).unwrap();

        apply_study_refresh(&mut tree.cursor(), &["S2".to_owned()], Vec::new());

        assert_eq!(key.resolve(&tree.patients), None);
    }

    #[test]
    fn study_key_disambiguates_patients_sharing_an_id() {
        // Two patients with an empty ID (grouped by name upstream).
        let tree = Tree::new(vec![
            patient("", "Alpha", &["S1"]),
            patient("", "Beta", &["S2"]),
        ]);
        let key = StudyKey {
            patient_id: String::new(),
            study_uid: "S2".to_owned(),
        };
        assert_eq!(key.resolve(&tree.patients), Some((1, 0)));
    }

    #[test]
    fn study_reload_replaces_series_and_instances_but_keeps_expansion() {
        let mut p = patient("P1", "Alpha", &["S1"]);
        p.studies[0].load_state = LoadState::Loaded;
        let mut se1 = series("SE1");
        se1.load_state = LoadState::Loaded;
        p.studies[0].series = vec![se1];
        let mut tree = Tree::new(vec![p]);
        tree.state.series_open[0][0] = vec![true];
        let key = StudyKey::of(&tree.patients, 0, 0).unwrap();

        let instance = |uid: &str| crate::backend::Instance {
            sop_instance_uid: uid.to_owned(),
            sop_class_uid: String::new(),
            instance_number: String::new(),
            attributes: Vec::new(),
        };
        let applied = apply_study_reload(
            &mut tree.cursor(),
            &key,
            vec![series("SE1"), series("SE2")],
            vec![("SE1".to_owned(), vec![instance("I1"), instance("I2")])],
        );

        assert!(applied);
        let study = &tree.patients[0].studies[0];
        assert_eq!(study.series.len(), 2);
        assert_eq!(study.series[0].instances.len(), 2);
        assert_eq!(study.series[0].load_state, LoadState::Loaded);
        assert_eq!(tree.state.series_open[0][0], vec![true, false]);
        tree.assert_shape();
    }

    // -- reconcile_scopes (plan-47) ---------------------------------------

    fn patient_scope(id: &str) -> ChangedScope {
        ChangedScope::patient(id)
    }

    fn study_scope(id: &str, uid: &str) -> ChangedScope {
        ChangedScope {
            patient_id: id.to_owned(),
            study_instance_uid: Some(uid.to_owned()),
            series_instance_uid: None,
        }
    }

    #[test]
    fn a_patient_scope_adds_removes_and_updates_only_inside_the_patient() {
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1", "S2"]),
            patient("P2", "Beta", &["T1"]),
        ]);
        tree.state.patients_open[1] = true;
        tree.state.studies_open[1][0] = true;
        tree.patients[1].studies[0].load_state = LoadState::Loaded;
        tree.patients[1].studies[0].series = vec![series("R1")];
        tree.state.series_open[1][0] = vec![true];
        tree.selection = TreeSelection {
            patient_idx: Some(1),
            study_idx: Some(0),
            ..Default::default()
        };

        // P1 lost S2, gained S3, and S1's description changed.
        let mut fresh = patient("P1", "Alpha", &["S1", "S3"]);
        fresh.studies[0].study_description = "re-read".to_owned();

        let outcome = reconcile_scopes(&mut tree.cursor(), &[patient_scope("P1")], vec![fresh]);

        assert_eq!(outcome.added, vec![("P1".to_owned(), "S3".to_owned())]);
        assert_eq!(outcome.updated, vec![("P1".to_owned(), "S1".to_owned())]);
        assert_eq!(outcome.removed, vec![("P1".to_owned(), "S2".to_owned())]);
        assert_eq!(
            tree.patients[0]
                .studies
                .iter()
                .map(|s| s.study_instance_uid.as_str())
                .collect::<Vec<_>>(),
            vec!["S1", "S3"]
        );
        // The sibling patient is untouched, down to its loaded series and the
        // positional state addressing it.
        assert_eq!(tree.patients[1].studies[0].series.len(), 1);
        assert_eq!(tree.patients[1].studies[0].load_state, LoadState::Loaded);
        assert!(tree.state.patients_open[1]);
        assert!(tree.state.studies_open[1][0]);
        assert_eq!(tree.state.series_open[1][0], vec![true]);
        assert_eq!(tree.selection.patient_idx, Some(1));
        assert_eq!(tree.selection.study_idx, Some(0));
        tree.assert_shape();
    }

    #[test]
    fn a_study_scope_leaves_the_patients_other_studies_alone() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1", "S2"])]);

        // An answer that mentions only S1, and over-answers with S9.
        let mut fresh = patient("P1", "Alpha", &["S1", "S9"]);
        fresh.studies[0].study_description = "re-read".to_owned();

        let outcome = reconcile_scopes(&mut tree.cursor(), &[study_scope("P1", "S1")], vec![fresh]);

        assert!(outcome.added.is_empty(), "S9 is outside the scope");
        assert!(outcome.removed.is_empty(), "S2 was not re-asked");
        assert_eq!(outcome.updated, vec![("P1".to_owned(), "S1".to_owned())]);
        assert_eq!(tree.patients[0].studies.len(), 2);
        tree.assert_shape();
    }

    #[test]
    fn a_study_scope_removes_the_study_the_answer_no_longer_has() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1", "S2"])]);

        let outcome = reconcile_scopes(&mut tree.cursor(), &[study_scope("P1", "S1")], Vec::new());

        assert_eq!(outcome.removed, vec![("P1".to_owned(), "S1".to_owned())]);
        assert_eq!(
            tree.patients[0]
                .studies
                .iter()
                .map(|s| s.study_instance_uid.as_str())
                .collect::<Vec<_>>(),
            vec!["S2"]
        );
        tree.assert_shape();
    }

    #[test]
    fn a_patient_reload_equals_what_a_requery_would_produce() {
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1", "S2"]),
            patient("P2", "Beta", &["T1"]),
        ]);

        let fresh = patient("P1", "Alpha", &["S2", "S3"]);
        reconcile_scopes(&mut tree.cursor(), &[patient_scope("P1")], vec![fresh]);

        // The whole-tree invariant, narrowed to one patient: the same content a
        // full query would have returned for every row.
        let expected = requery(vec![
            patient("P1", "Alpha", &["S2", "S3"]),
            patient("P2", "Beta", &["T1"]),
        ]);
        assert_eq!(tree.ids(), vec!["P1", "P2"]);
        for (got, want) in tree.patients.iter().zip(expected.iter()) {
            assert_eq!(
                got.studies
                    .iter()
                    .map(|s| s.study_instance_uid.clone())
                    .collect::<Vec<_>>(),
                want.studies
                    .iter()
                    .map(|s| s.study_instance_uid.clone())
                    .collect::<Vec<_>>()
            );
        }
        tree.assert_shape();
    }

    #[test]
    fn an_unchanged_study_set_keeps_expansion_selection_and_loaded_series() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"])]);
        tree.state.patients_open[0] = true;
        tree.state.studies_open[0][0] = true;
        tree.patients[0].studies[0].load_state = LoadState::Loaded;
        tree.patients[0].studies[0].series = vec![series("R1")];
        tree.state.series_open[0][0] = vec![true];
        tree.selection = TreeSelection {
            patient_idx: Some(0),
            study_idx: Some(0),
            ..Default::default()
        };

        let outcome = reconcile_scopes(
            &mut tree.cursor(),
            &[patient_scope("P1")],
            vec![patient("P1", "Alpha", &["S1"])],
        );

        assert!(!outcome.structural);
        assert!(outcome.added.is_empty() && outcome.removed.is_empty());
        assert_eq!(tree.patients[0].studies[0].series.len(), 1);
        assert_eq!(tree.patients[0].studies[0].load_state, LoadState::Loaded);
        assert!(tree.state.studies_open[0][0]);
        assert_eq!(tree.state.series_open[0][0], vec![true]);
        assert_eq!(tree.selection.study_idx, Some(0));
        tree.assert_shape();
    }

    #[test]
    fn a_patient_whose_studies_all_vanished_is_removed_and_the_selection_falls_back() {
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P2", "Beta", &["T1"]),
        ]);
        tree.selection = TreeSelection {
            patient_idx: Some(0),
            study_idx: Some(0),
            ..Default::default()
        };

        let outcome = reconcile_scopes(&mut tree.cursor(), &[patient_scope("P1")], Vec::new());

        assert!(outcome.structural);
        assert_eq!(outcome.removed, vec![("P1".to_owned(), "S1".to_owned())]);
        assert_eq!(tree.ids(), vec!["P2"]);
        // Falls back rather than jumping to the neighbour that now sits at 0.
        assert_eq!(tree.selection, TreeSelection::default());
        tree.assert_shape();
    }

    #[test]
    fn two_rows_with_one_patient_id_reload_the_first_and_the_removal_agrees() {
        // The tree can hold two rows with the same ID (`StudyKey::resolve`
        // documents why). `merge_patients` folds into the first, so the removal
        // has to mean the same row (plan-47 §5.5).
        let mut tree = Tree::new(vec![
            patient("P1", "Alpha", &["S1"]),
            patient("P1", "Zeta", &["S2"]),
        ]);

        let outcome = reconcile_scopes(
            &mut tree.cursor(),
            &[patient_scope("P1")],
            vec![patient("P1", "Alpha", &["S3"])],
        );

        assert_eq!(outcome.added, vec![("P1".to_owned(), "S3".to_owned())]);
        assert_eq!(outcome.removed, vec![("P1".to_owned(), "S1".to_owned())]);
        assert_eq!(tree.patients.len(), 2);
        assert_eq!(
            tree.patients[0]
                .studies
                .iter()
                .map(|s| s.study_instance_uid.as_str())
                .collect::<Vec<_>>(),
            vec!["S3"]
        );
        // The second row was never described and is left exactly as it was.
        assert_eq!(
            tree.patients[1]
                .studies
                .iter()
                .map(|s| s.study_instance_uid.as_str())
                .collect::<Vec<_>>(),
            vec!["S2"]
        );
        tree.assert_shape();
    }

    #[test]
    fn a_scope_naming_another_patient_touches_nothing_here() {
        let mut tree = Tree::new(vec![patient("P1", "Alpha", &["S1"])]);

        let outcome = reconcile_scopes(&mut tree.cursor(), &[patient_scope("P9")], Vec::new());

        assert!(!outcome.structural);
        assert_eq!(tree.patients[0].studies.len(), 1);
        tree.assert_shape();
    }
}
