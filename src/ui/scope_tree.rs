//! The tri-state scope tree shared by the tabs that operate on a whole DICOM
//! hierarchy scope ("Create Zip file…", and the anonymizer of plan-33).
//!
//! [`ScopeTree`] owns the Patient → Study → Series → Instance nodes, the user's
//! checkbox selection, and the progress of the background fetch that fills it
//! ([`crate::app::scope_fetch_worker`]). A tab seeds it from the in-memory
//! browser model, feeds it the worker's [`ScopeFetchMsg`]s, renders it with
//! [`ScopeTree::show`], and finally walks the checked-and-retrieved instances
//! with [`ScopeTree::for_each_selected`].
//!
//! The selection tab of plan-67 uses the same tree without retrieving anything
//! ([`ScopeTree::query_only`]) and hands the checked set on as UIDs
//! ([`ScopeTree::to_trans_move_spec`], [`ScopeTree::checked_subset`]).
//!
//! Instance selection is the source of truth; the Series/Study/Patient states
//! are always derived from it, so a partially-checked parent can never
//! disagree with its children.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use egui::{Color32, RichText, Ui};

use crate::backend::modality_from_sop_class_uid;
use crate::backend::scope_fetch::{ScopeFetchMsg, ScopeSpec};
use crate::backend::trans_move::{
    SeriesInstances, StudySeries, TransMoveInstance, TransMoveSeries, TransMoveSpec, TransMoveStudy,
};

const AVAILABLE_COLOR: Color32 = Color32::from_rgb(232, 232, 236);
const MISSING_COLOR: Color32 = Color32::from_rgb(120, 120, 128);

// ---------------------------------------------------------------------------
// Tree model
// ---------------------------------------------------------------------------

struct InstanceNode {
    sop_uid: String,
    sop_class_uid: String,
    instance_number: String,
    /// User selection (source of truth; parent states are derived).
    checked: bool,
    /// True once the file is present in the temp folder.
    available: bool,
    /// Temp-folder path of the retrieved file.
    path: Option<PathBuf>,
    /// Retrieval error, if any.
    error: Option<String>,
    note: Option<RowNote>,
}

struct SeriesNode {
    series_uid: String,
    modality: String,
    description: String,
    instances: Vec<InstanceNode>,
    /// Instances are still being queried.
    loading: bool,
    /// `instances` is the series' complete list, as an IMAGE-level query
    /// answered it. Only then can "every instance checked" mean "the whole
    /// series".
    listed: bool,
    open: bool,
    /// Check value applied to instances that arrive later.
    desired_check: bool,
    /// SOP UID of the instance last clicked, where a Shift-click range starts.
    anchor: Option<String>,
    note: Option<RowNote>,
}

struct StudyNode {
    study_uid: String,
    date: String,
    description: String,
    series: Vec<SeriesNode>,
    /// Series are still being queried.
    loading: bool,
    /// `series` is the study's complete list, as a SERIES-level query
    /// answered it (not just the one series a series scope was opened on).
    whole: bool,
    open: bool,
    desired_check: bool,
    note: Option<RowNote>,
}

/// A dimmed suffix on a row, with more on hover: why a search hit matched
/// (plan-67 §5.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowNote {
    pub text: String,
    pub hover: String,
}

/// Show `note` (if any) after a row's label.
fn note_label(ui: &mut Ui, note: Option<&RowNote>) {
    if let Some(note) = note {
        ui.label(RichText::new(&note.text).weak())
            .on_hover_text(&note.hover);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tri {
    Unchecked,
    Partial,
    Checked,
}

fn series_tri(s: &SeriesNode) -> Tri {
    if s.instances.is_empty() {
        return if s.desired_check {
            Tri::Checked
        } else {
            Tri::Unchecked
        };
    }
    let checked = s.instances.iter().filter(|i| i.checked).count();
    if checked == 0 {
        Tri::Unchecked
    } else if checked == s.instances.len() {
        Tri::Checked
    } else {
        Tri::Partial
    }
}

/// Fold the tri-states of one level into the state of its parent. An empty
/// level is `Unchecked`; the callers that have a `desired_check` to fall back
/// on handle that case before calling this.
fn combine_tri(children: impl Iterator<Item = Tri>) -> Tri {
    let mut all_checked = true;
    let mut all_unchecked = true;
    let mut any = false;
    for tri in children {
        any = true;
        match tri {
            Tri::Checked => all_unchecked = false,
            Tri::Unchecked => all_checked = false,
            Tri::Partial => {
                all_checked = false;
                all_unchecked = false;
            }
        }
    }
    if !any || all_unchecked {
        Tri::Unchecked
    } else if all_checked {
        Tri::Checked
    } else {
        Tri::Partial
    }
}

fn study_tri(st: &StudyNode) -> Tri {
    if st.series.is_empty() {
        return if st.desired_check {
            Tri::Checked
        } else {
            Tri::Unchecked
        };
    }
    combine_tri(st.series.iter().map(series_tri))
}

fn patient_tri(studies: &[StudyNode]) -> Tri {
    combine_tri(studies.iter().map(study_tri))
}

fn set_series_checked(s: &mut SeriesNode, val: bool) {
    s.desired_check = val;
    for i in &mut s.instances {
        i.checked = val;
    }
}

fn set_study_checked(st: &mut StudyNode, val: bool) {
    st.desired_check = val;
    for s in &mut st.series {
        set_series_checked(s, val);
    }
}

/// Render a tri-state checkbox. Returns `Some(new_value)` when clicked: a click
/// on a fully-checked box clears it; a click on an unchecked or partial box
/// selects everything below.
fn tri_checkbox(ui: &mut Ui, state: Tri) -> Option<bool> {
    let mut checked = matches!(state, Tri::Checked);
    let resp = ui.add(
        egui::Checkbox::without_text(&mut checked).indeterminate(matches!(state, Tri::Partial)),
    );
    if resp.clicked() { Some(checked) } else { None }
}

/// The order a series' instances are shown in: by InstanceNumber, numbers
/// before anything unparsable, ties in stored order. Display only — storage
/// stays in archive answer order, and the returned values index it.
fn display_order(instances: &[InstanceNode]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..instances.len()).collect();
    order.sort_by_cached_key(|&i| {
        let n = instances[i].instance_number.trim().parse::<i64>().ok();
        (n.is_none(), n.unwrap_or(0))
    });
    order
}

/// The stored indices shown from `a` to `b` (both inclusive, either order).
/// `None` when either is not in `order`.
fn display_range(order: &[usize], a: usize, b: usize) -> Option<&[usize]> {
    let pa = order.iter().position(|&i| i == a)?;
    let pb = order.iter().position(|&i| i == b)?;
    Some(&order[pa.min(pb)..=pa.max(pb)])
}

/// The user clicked instance `ii`'s checkbox, which now reads `val`. With
/// Shift held, every instance shown between the series' anchor and `ii` takes
/// `val` too. The clicked instance becomes the next anchor either way.
fn click_instance(s: &mut SeriesNode, order: &[usize], ii: usize, val: bool, shift: bool) {
    let anchor = s
        .anchor
        .as_deref()
        .and_then(|uid| s.instances.iter().position(|i| i.sop_uid == uid));
    match anchor
        .filter(|_| shift)
        .and_then(|a| display_range(order, a, ii))
    {
        Some(range) => {
            for &i in range {
                s.instances[i].checked = val;
            }
        }
        None => s.instances[ii].checked = val,
    }
    s.anchor = Some(s.instances[ii].sop_uid.clone());
}

/// A per-series context-menu command.
#[derive(Clone, Copy)]
enum SeriesOp {
    CheckAll,
    CheckNone,
    Invert,
}

fn apply_series_op(s: &mut SeriesNode, op: SeriesOp) {
    match op {
        SeriesOp::CheckAll => set_series_checked(s, true),
        SeriesOp::CheckNone => set_series_checked(s, false),
        SeriesOp::Invert => {
            s.desired_check = !s.desired_check;
            for i in &mut s.instances {
                i.checked = !i.checked;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Selected-instance view
// ---------------------------------------------------------------------------

/// One checked instance that has been retrieved, together with the metadata of
/// its ancestors — everything a consumer needs to name it in an archive or an
/// output folder without reaching back into the tree. Consumers read the
/// fields they need; the zip tab uses everything but the two below.
pub struct SelectedInstance<'a> {
    pub study_uid: &'a str,
    pub study_date: &'a str,
    pub study_description: &'a str,
    pub series_uid: &'a str,
    pub modality: &'a str,
    pub series_description: &'a str,
    pub sop_uid: &'a str,
    /// Carried through the whole fetch (the retrieval needs it) but not used by
    /// the zip layout; the anonymizer dispatches on it.
    #[allow(dead_code)]
    pub sop_class_uid: &'a str,
    #[allow(dead_code)]
    pub instance_number: &'a str,
    /// The retrieved file in the job's temp folder.
    pub path: &'a Path,
}

// ---------------------------------------------------------------------------
// ScopeTree
// ---------------------------------------------------------------------------

pub struct ScopeTree {
    patient_name: String,
    patient_id: String,
    studies: Vec<StudyNode>,

    /// Files retrieved before their instance node existed in the tree.
    pending_retrieved: HashMap<String, PathBuf>,
    /// Retrieval errors received before their instance node existed.
    pending_errors: HashMap<String, String>,

    /// Hierarchy querying has finished.
    query_done: bool,
    /// Instance retrieval has finished.
    retrieve_done: bool,
    /// Non-fatal query errors, for the tab's warning line.
    query_errors: Vec<String>,

    /// Nothing is retrieved into this tree (the selection tab): instances are
    /// not dimmed as "not yet retrieved".
    query_only: bool,

    patient_note: Option<RowNote>,

    /// Distinguishes this tree's egui row ids from another tab's.
    id_salt: &'static str,
}

impl ScopeTree {
    /// `id_salt` must differ per tab kind so two trees never share row ids.
    pub fn new(patient_name: String, patient_id: String, id_salt: &'static str) -> Self {
        Self {
            patient_name,
            patient_id,
            studies: Vec::new(),
            pending_retrieved: HashMap::new(),
            pending_errors: HashMap::new(),
            query_done: false,
            retrieve_done: false,
            query_errors: Vec::new(),
            query_only: false,
            patient_note: None,
            id_salt,
        }
    }

    /// A tree whose fetch only queries (plan-67 §4.1).
    pub fn query_only(mut self) -> Self {
        self.query_only = true;
        self
    }

    pub fn patient_name(&self) -> &str {
        &self.patient_name
    }

    pub fn patient_id(&self) -> &str {
        &self.patient_id
    }

    pub fn query_done(&self) -> bool {
        self.query_done
    }

    pub fn retrieve_done(&self) -> bool {
        self.retrieve_done
    }

    pub fn query_errors(&self) -> &[String] {
        &self.query_errors
    }

    // ── Seeding (from the in-memory browser model, before the worker starts) ─

    pub fn seed_study(
        &mut self,
        study_uid: String,
        date: String,
        description: String,
        loading: bool,
        open: bool,
    ) {
        if self.studies.iter().any(|s| s.study_uid == study_uid) {
            return;
        }
        self.studies.push(StudyNode {
            study_uid,
            date,
            description,
            series: Vec::new(),
            loading,
            whole: false,
            open,
            desired_check: true,
            note: None,
        });
    }

    pub fn seed_series(
        &mut self,
        study_uid: &str,
        series_uid: String,
        modality: String,
        description: String,
        loading: bool,
        open: bool,
    ) {
        if let Some(st) = self.studies.iter_mut().find(|s| s.study_uid == study_uid) {
            if st.series.iter().any(|s| s.series_uid == series_uid) {
                return;
            }
            let desired_check = st.desired_check;
            st.series.push(SeriesNode {
                series_uid,
                modality,
                description,
                instances: Vec::new(),
                loading,
                listed: false,
                open,
                desired_check,
                anchor: None,
                note: None,
            });
        }
    }

    pub fn seed_instance(
        &mut self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: String,
        sop_class_uid: String,
        instance_number: String,
    ) {
        if let Some(st) = self.studies.iter_mut().find(|s| s.study_uid == study_uid)
            && let Some(s) = st.series.iter_mut().find(|s| s.series_uid == series_uid)
        {
            if s.instances.iter().any(|i| i.sop_uid == sop_uid) {
                return;
            }
            let checked = s.desired_check;
            s.instances.push(InstanceNode {
                sop_uid,
                sop_class_uid,
                instance_number,
                checked,
                available: false,
                path: None,
                error: None,
                note: None,
            });
        }
    }

    // ── Seeding a complete tree (search results, plan-67 §5) ──────────────
    //
    // A tree built entirely from the browser model, with no fetch behind it:
    // the caller says what the model knows to be complete, sets the checks
    // and notes, then calls `mark_fetch_finished`.

    fn study_mut(&mut self, study_uid: &str) -> Option<&mut StudyNode> {
        self.studies.iter_mut().find(|s| s.study_uid == study_uid)
    }

    fn series_mut(&mut self, study_uid: &str, series_uid: &str) -> Option<&mut SeriesNode> {
        self.study_mut(study_uid)?
            .series
            .iter_mut()
            .find(|s| s.series_uid == series_uid)
    }

    fn instance_mut(
        &mut self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
    ) -> Option<&mut InstanceNode> {
        self.series_mut(study_uid, series_uid)?
            .instances
            .iter_mut()
            .find(|i| i.sop_uid == sop_uid)
    }

    /// The seeded series list is the study's complete one.
    pub fn mark_study_whole(&mut self, study_uid: &str) {
        if let Some(st) = self.study_mut(study_uid) {
            st.whole = true;
        }
    }

    /// The seeded instance list is the series' complete one.
    pub fn mark_series_listed(&mut self, study_uid: &str, series_uid: &str) {
        if let Some(s) = self.series_mut(study_uid, series_uid) {
            s.listed = true;
        }
    }

    pub fn set_instance_checked(
        &mut self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        val: bool,
    ) {
        if let Some(i) = self.instance_mut(study_uid, series_uid, sop_uid) {
            i.checked = val;
        }
    }

    pub fn set_patient_note(&mut self, note: RowNote) {
        self.patient_note = Some(note);
    }

    pub fn set_study_note(&mut self, study_uid: &str, note: RowNote) {
        if let Some(st) = self.study_mut(study_uid) {
            st.note = Some(note);
        }
    }

    pub fn set_series_note(&mut self, study_uid: &str, series_uid: &str, note: RowNote) {
        if let Some(s) = self.series_mut(study_uid, series_uid) {
            s.note = Some(note);
        }
    }

    pub fn set_instance_note(
        &mut self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        note: RowNote,
    ) {
        if let Some(i) = self.instance_mut(study_uid, series_uid, sop_uid) {
            i.note = Some(note);
        }
    }

    // ── Message handling ──────────────────────────────────────────────────

    /// Apply one drained batch of worker messages. Batched rather than applied
    /// one at a time so the deferred `Retrieved`/`RetrieveError` messages —
    /// those that arrived before their instance node existed — are re-tried
    /// once per drain instead of once per message.
    pub fn apply_msgs(&mut self, msgs: impl IntoIterator<Item = ScopeFetchMsg>) {
        let mut got_any = false;
        for msg in msgs {
            got_any = true;
            self.apply_msg(msg);
        }
        if got_any {
            self.apply_pending();
        }
    }

    /// The worker channel disconnected: assume everything that was coming has
    /// arrived.
    pub fn mark_fetch_finished(&mut self) {
        self.query_done = true;
        self.retrieve_done = true;
    }

    fn apply_msg(&mut self, msg: ScopeFetchMsg) {
        match msg {
            ScopeFetchMsg::SeriesFound { study_uid, series } => {
                if let Some(st) = self.studies.iter_mut().find(|s| s.study_uid == study_uid) {
                    st.loading = false;
                    st.whole = true;
                    let desired_check = st.desired_check;
                    for seed in series {
                        if st.series.iter().any(|s| s.series_uid == seed.series_uid) {
                            continue;
                        }
                        st.series.push(SeriesNode {
                            series_uid: seed.series_uid,
                            modality: seed.modality,
                            description: seed.description,
                            instances: Vec::new(),
                            loading: true,
                            listed: false,
                            open: false,
                            desired_check,
                            anchor: None,
                            note: None,
                        });
                    }
                }
            }
            ScopeFetchMsg::InstancesFound {
                study_uid,
                series_uid,
                instances,
            } => {
                if let Some(st) = self.studies.iter_mut().find(|s| s.study_uid == study_uid)
                    && let Some(s) = st.series.iter_mut().find(|s| s.series_uid == series_uid)
                {
                    s.loading = false;
                    s.listed = true;
                    let checked = s.desired_check;
                    for seed in instances {
                        if s.instances.iter().any(|i| i.sop_uid == seed.sop_uid) {
                            continue;
                        }
                        s.instances.push(InstanceNode {
                            sop_uid: seed.sop_uid,
                            sop_class_uid: seed.sop_class_uid,
                            instance_number: seed.instance_number,
                            checked,
                            available: false,
                            path: None,
                            error: None,
                            note: None,
                        });
                    }
                }
            }
            ScopeFetchMsg::QueryError(e) => self.query_errors.push(e),
            ScopeFetchMsg::QueryDone => {
                self.query_done = true;
                for st in &mut self.studies {
                    st.loading = false;
                    for s in &mut st.series {
                        s.loading = false;
                    }
                }
            }
            ScopeFetchMsg::Retrieved { sop_uid, path } => {
                if !self.mark_retrieved(&sop_uid, &path) {
                    self.pending_retrieved.insert(sop_uid, path);
                }
            }
            ScopeFetchMsg::RetrieveError { sop_uid, error } => {
                if !self.mark_error(&sop_uid, &error) {
                    self.pending_errors.insert(sop_uid, error);
                }
            }
            ScopeFetchMsg::RetrieveDone => self.retrieve_done = true,
        }
    }

    fn mark_retrieved(&mut self, sop_uid: &str, path: &Path) -> bool {
        for st in &mut self.studies {
            for s in &mut st.series {
                for i in &mut s.instances {
                    if i.sop_uid == sop_uid {
                        i.available = true;
                        i.path = Some(path.to_owned());
                        i.error = None;
                        return true;
                    }
                }
            }
        }
        false
    }

    fn mark_error(&mut self, sop_uid: &str, error: &str) -> bool {
        for st in &mut self.studies {
            for s in &mut st.series {
                for i in &mut s.instances {
                    if i.sop_uid == sop_uid {
                        i.error = Some(error.to_owned());
                        return true;
                    }
                }
            }
        }
        false
    }

    fn apply_pending(&mut self) {
        if self.pending_retrieved.is_empty() && self.pending_errors.is_empty() {
            return;
        }
        let mut retrieved = std::mem::take(&mut self.pending_retrieved);
        let mut errors = std::mem::take(&mut self.pending_errors);
        for st in &mut self.studies {
            for s in &mut st.series {
                for i in &mut s.instances {
                    if let Some(p) = retrieved.remove(&i.sop_uid) {
                        i.available = true;
                        i.path = Some(p);
                        i.error = None;
                    }
                    if let Some(e) = errors.remove(&i.sop_uid) {
                        i.error = Some(e);
                    }
                }
            }
        }
        self.pending_retrieved = retrieved;
        self.pending_errors = errors;
    }

    // ── Counts / iteration ────────────────────────────────────────────────

    /// (total instances known, retrieved instances).
    pub fn retrieval_counts(&self) -> (usize, usize) {
        let mut total = 0;
        let mut available = 0;
        for st in &self.studies {
            for s in &st.series {
                for i in &s.instances {
                    total += 1;
                    if i.available {
                        available += 1;
                    }
                }
            }
        }
        (total, available)
    }

    /// (checked instances, checked instances that are available).
    pub fn selection_counts(&self) -> (usize, usize) {
        let mut checked = 0;
        let mut ready = 0;
        for st in &self.studies {
            for s in &st.series {
                for i in &s.instances {
                    if i.checked {
                        checked += 1;
                        if i.available {
                            ready += 1;
                        }
                    }
                }
            }
        }
        (checked, ready)
    }

    /// Check or clear every instance of a series — the defacing table's
    /// *Leave out* (plan-57 §4.4).
    pub fn set_series_checked(&mut self, series_uid: &str, val: bool) {
        for st in &mut self.studies {
            for s in &mut st.series {
                if s.series_uid == series_uid {
                    set_series_checked(s, val);
                }
            }
        }
    }

    /// Visit every instance that is both checked and retrieved, in tree order.
    pub fn for_each_selected(&self, mut f: impl FnMut(SelectedInstance<'_>)) {
        for st in &self.studies {
            for s in &st.series {
                for i in &s.instances {
                    if i.checked
                        && i.available
                        && let Some(path) = &i.path
                    {
                        f(SelectedInstance {
                            study_uid: &st.study_uid,
                            study_date: &st.date,
                            study_description: &st.description,
                            series_uid: &s.series_uid,
                            modality: &s.modality,
                            series_description: &s.description,
                            sop_uid: &i.sop_uid,
                            sop_class_uid: &i.sop_class_uid,
                            instance_number: &i.instance_number,
                            path,
                        });
                    }
                }
            }
        }
    }

    /// Series with at least one checked instance.
    pub fn checked_series_count(&self) -> usize {
        self.studies
            .iter()
            .flat_map(|st| &st.series)
            .filter(|s| s.instances.iter().any(|i| i.checked))
            .count()
    }

    // ── Hand-over (plan-67 §4.4) ──────────────────────────────────────────

    /// The checked set as a Trans-Move spec. A series is `All` only when the
    /// query listed it completely and every instance is checked; with some
    /// checked it is `Only` those; with none it is left out. A study is `All`
    /// when its series list is complete and every series in it is `All`.
    pub fn to_trans_move_spec(&self, source_label: String) -> TransMoveSpec {
        let mut studies = Vec::new();
        for st in &self.studies {
            let mut series = Vec::new();
            let mut every_series_whole = st.whole;
            for s in &st.series {
                let checked: Vec<TransMoveInstance> = s
                    .instances
                    .iter()
                    .filter(|i| i.checked)
                    .map(|i| TransMoveInstance {
                        sop_uid: i.sop_uid.clone(),
                        sop_class_uid: i.sop_class_uid.clone(),
                        instance_number: i.instance_number.clone(),
                    })
                    .collect();
                if checked.is_empty() {
                    every_series_whole = false;
                    continue;
                }
                let instances = if s.listed && checked.len() == s.instances.len() {
                    SeriesInstances::All { known: checked }
                } else {
                    every_series_whole = false;
                    SeriesInstances::Only(checked)
                };
                series.push(TransMoveSeries {
                    series_uid: s.series_uid.clone(),
                    series_label: format!("[{}] {}", s.modality, s.description),
                    modality: s.modality.clone(),
                    instances,
                });
            }
            if series.is_empty() {
                continue;
            }
            studies.push(TransMoveStudy {
                study_uid: st.study_uid.clone(),
                series: if every_series_whole {
                    StudySeries::All { known: series }
                } else {
                    StudySeries::Only(series)
                },
            });
        }
        TransMoveSpec {
            studies,
            source_label,
        }
    }

    /// A new tree holding only the checked instances (all checked), and the
    /// scope that retrieves exactly them — how the selection hands over to
    /// *Create Zip file…* and *Modify / Anonymize…*.
    pub fn checked_subset(&self, id_salt: &'static str) -> (ScopeTree, ScopeSpec) {
        let mut tree = ScopeTree::new(self.patient_name.clone(), self.patient_id.clone(), id_salt);
        let mut items = Vec::new();
        let series_total = self.checked_series_count();
        for st in &self.studies {
            for s in &st.series {
                let order = display_order(&s.instances);
                let mut checked = order.iter().map(|&i| &s.instances[i]).filter(|i| i.checked);
                let Some(first) = checked.next() else {
                    continue;
                };
                tree.seed_study(
                    st.study_uid.clone(),
                    st.date.clone(),
                    st.description.clone(),
                    false,
                    true,
                );
                tree.seed_series(
                    &st.study_uid,
                    s.series_uid.clone(),
                    s.modality.clone(),
                    s.description.clone(),
                    false,
                    series_total == 1,
                );
                for i in std::iter::once(first).chain(checked) {
                    tree.seed_instance(
                        &st.study_uid,
                        &s.series_uid,
                        i.sop_uid.clone(),
                        i.sop_class_uid.clone(),
                        i.instance_number.clone(),
                    );
                    items.push((
                        st.study_uid.clone(),
                        s.series_uid.clone(),
                        i.sop_uid.clone(),
                        i.sop_class_uid.clone(),
                    ));
                }
            }
        }
        (tree, ScopeSpec::Instances(items))
    }

    // ── Rendering ─────────────────────────────────────────────────────────

    /// Render the checkbox tree. The fields it needs are taken apart up front so
    /// the egui closures borrow disjoint data rather than all of `self`.
    // Index-based iteration is deliberate: `si`/`ri`/`ii` feed egui's per-row ID
    // salts and index parallel nested Vecs, so `enumerate()` would not simplify it.
    #[allow(clippy::needless_range_loop)]
    pub fn show(&mut self, ui: &mut Ui) {
        let studies = &mut self.studies;
        let patient_name = self.patient_name.as_str();
        let patient_id = self.patient_id.as_str();
        let salt = self.id_salt;
        let query_only = self.query_only;
        let patient_note = self.patient_note.as_ref();

        // ── Patient row ────────────────────────────────────────────────────
        ui.horizontal(|ui| {
            let tri = patient_tri(studies);
            if let Some(val) = tri_checkbox(ui, tri) {
                for st in studies.iter_mut() {
                    set_study_checked(st, val);
                }
            }
            ui.label(RichText::new(format!("👤 {patient_name} [{patient_id}]")).strong());
            note_label(ui, patient_note);
        });

        for si in 0..studies.len() {
            // ── Study row ──────────────────────────────────────────────────
            let stu_tri = study_tri(&studies[si]);
            let stu_open = studies[si].open;
            ui.indent((salt, "stu", si), |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Button::selectable(
                            false,
                            if stu_open { "▾" } else { "▸" },
                        ))
                        .clicked()
                    {
                        studies[si].open = !studies[si].open;
                    }
                    if let Some(val) = tri_checkbox(ui, stu_tri) {
                        set_study_checked(&mut studies[si], val);
                    }
                    let st = &studies[si];
                    let label = format!(
                        "📋 {} – {}",
                        if st.date.is_empty() { "—" } else { &st.date },
                        if st.description.is_empty() {
                            "(no description)"
                        } else {
                            &st.description
                        }
                    );
                    ui.label(label);
                    note_label(ui, st.note.as_ref());
                    if st.loading {
                        ui.add(egui::Spinner::new().size(12.0));
                    }
                });

                if !studies[si].open {
                    return;
                }

                for ri in 0..studies[si].series.len() {
                    // ── Series row ─────────────────────────────────────────
                    let ser_tri = series_tri(&studies[si].series[ri]);
                    let ser_open = studies[si].series[ri].open;
                    let mut series_op = None;
                    ui.indent((salt, "ser", si, ri), |ui| {
                        ui.horizontal(|ui| {
                            if ui
                                .add(egui::Button::selectable(
                                    false,
                                    if ser_open { "▾" } else { "▸" },
                                ))
                                .clicked()
                            {
                                studies[si].series[ri].open = !studies[si].series[ri].open;
                            }
                            if let Some(val) = tri_checkbox(ui, ser_tri) {
                                set_series_checked(&mut studies[si].series[ri], val);
                            }
                            let s = &studies[si].series[ri];
                            let label = format!(
                                "📁 [{}] {} ({} img)",
                                if s.modality.is_empty() {
                                    "??"
                                } else {
                                    &s.modality
                                },
                                if s.description.is_empty() {
                                    "(no description)"
                                } else {
                                    &s.description
                                },
                                s.instances.len()
                            );
                            let loading = s.loading;
                            let note = s.note.clone();
                            ui.label(label).context_menu(|ui| {
                                for (text, op) in [
                                    ("Check all", SeriesOp::CheckAll),
                                    ("Check none", SeriesOp::CheckNone),
                                    ("Invert", SeriesOp::Invert),
                                ] {
                                    if ui.button(text).clicked() {
                                        series_op = Some(op);
                                        ui.close();
                                    }
                                }
                            });
                            note_label(ui, note.as_ref());
                            if loading {
                                ui.add(egui::Spinner::new().size(12.0));
                            }
                        });
                        if let Some(op) = series_op.take() {
                            apply_series_op(&mut studies[si].series[ri], op);
                        }

                        if !studies[si].series[ri].open {
                            return;
                        }

                        // Shown by InstanceNumber; `ii` stays the stored index, so
                        // row ids and the anchor survive the sort.
                        let order = display_order(&studies[si].series[ri].instances);
                        let mut click = None;
                        for &ii in &order {
                            // ── Instance row ───────────────────────────────
                            ui.indent((salt, "inst", si, ri, ii), |ui| {
                                ui.horizontal(|ui| {
                                    let inst = &studies[si].series[ri].instances[ii];
                                    let mut checked = inst.checked;
                                    if ui
                                        .add(egui::Checkbox::without_text(&mut checked))
                                        .on_hover_text("Shift-click: set a range")
                                        .clicked()
                                    {
                                        let shift = ui.input(|i| i.modifiers.shift);
                                        click = Some((ii, checked, shift));
                                    }
                                    let uid_tail = {
                                        let u = &inst.sop_uid;
                                        &u[u.len().saturating_sub(12)..]
                                    };
                                    let class = modality_from_sop_class_uid(&inst.sop_class_uid);
                                    let label = if class.is_empty() {
                                        format!("🖼 #{} […{}]", inst.instance_number, uid_tail)
                                    } else {
                                        format!(
                                            "🖼 #{} {class} […{}]",
                                            inst.instance_number, uid_tail
                                        )
                                    };
                                    let shown = inst.available || query_only;
                                    let color = if shown {
                                        AVAILABLE_COLOR
                                    } else {
                                        MISSING_COLOR
                                    };
                                    let resp = ui.label(RichText::new(label).color(color));
                                    if let Some(err) = &inst.error {
                                        ui.label(RichText::new("⚠").color(Color32::RED))
                                            .on_hover_text(err);
                                    } else if shown {
                                        resp.on_hover_text(format!(
                                            "{}\nSOP Class {}",
                                            inst.sop_uid, inst.sop_class_uid
                                        ));
                                    } else {
                                        resp.on_hover_text("Not yet retrieved");
                                    }
                                    note_label(ui, inst.note.as_ref());
                                });
                            });
                        }
                        if let Some((ii, val, shift)) = click {
                            click_instance(&mut studies[si].series[ri], &order, ii, val, shift);
                        }
                    });
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::scope_fetch::{InstanceSeed, SeriesSeed};

    /// A tree over one study whose series list and instance lists came from
    /// queries: `series` is `(series_uid, instance count)`.
    fn queried_tree(series: &[(&str, usize)]) -> ScopeTree {
        let mut tree = ScopeTree::new("Doe^J".into(), "P1".into(), "test").query_only();
        tree.seed_study("ST".into(), String::new(), String::new(), true, true);
        let mut msgs = vec![ScopeFetchMsg::SeriesFound {
            study_uid: "ST".into(),
            series: series
                .iter()
                .map(|(uid, _)| SeriesSeed {
                    series_uid: (*uid).into(),
                    modality: "CT".into(),
                    description: String::new(),
                })
                .collect(),
        }];
        for (uid, n) in series {
            msgs.push(ScopeFetchMsg::InstancesFound {
                study_uid: "ST".into(),
                series_uid: (*uid).into(),
                instances: (1..=*n)
                    .map(|k| InstanceSeed {
                        sop_uid: format!("{uid}.{k}"),
                        sop_class_uid: "1.2.840.10008.5.1.4.1.1.2".into(),
                        instance_number: k.to_string(),
                    })
                    .collect(),
            });
        }
        msgs.push(ScopeFetchMsg::QueryDone);
        tree.apply_msgs(msgs);
        tree
    }

    fn uncheck(tree: &mut ScopeTree, sop_uid: &str) {
        for st in &mut tree.studies {
            for s in &mut st.series {
                for i in &mut s.instances {
                    if i.sop_uid == sop_uid {
                        i.checked = false;
                    }
                }
            }
        }
    }

    fn sops(list: &[TransMoveInstance]) -> Vec<&str> {
        list.iter().map(|i| i.sop_uid.as_str()).collect()
    }

    #[test]
    fn everything_checked_is_the_whole_study() {
        let tree = queried_tree(&[("A", 3), ("B", 2)]);
        let spec = tree.to_trans_move_spec(String::new());
        assert_eq!(spec.studies.len(), 1);
        let StudySeries::All { known } = &spec.studies[0].series else {
            panic!("expected the whole study");
        };
        assert_eq!(known.len(), 2);
        assert!(!spec.has_instance_subset());
    }

    #[test]
    fn partial_and_empty_series() {
        let mut tree = queried_tree(&[("A", 3), ("B", 2), ("C", 2)]);
        // A: one instance off → Only the other two. B: untouched → All.
        // C: everything off → left out.
        uncheck(&mut tree, "A.2");
        uncheck(&mut tree, "C.1");
        uncheck(&mut tree, "C.2");
        let spec = tree.to_trans_move_spec(String::new());
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("a partial study must list its series");
        };
        assert_eq!(series.len(), 2);
        assert_eq!(series[0].series_uid, "A");
        let SeriesInstances::Only(list) = &series[0].instances else {
            panic!("A is partial");
        };
        assert_eq!(sops(list), ["A.1", "A.3"]);
        assert_eq!(series[1].series_uid, "B");
        assert!(matches!(series[1].instances, SeriesInstances::All { .. }));
    }

    #[test]
    fn a_study_with_nothing_checked_is_left_out() {
        let mut tree = queried_tree(&[("A", 1)]);
        uncheck(&mut tree, "A.1");
        assert!(tree.to_trans_move_spec(String::new()).studies.is_empty());
    }

    /// A series scope seeds the study without querying its series: the one
    /// series fully checked is the whole series, but not the whole study.
    #[test]
    fn series_scope_is_never_the_whole_study() {
        let mut tree = ScopeTree::new(String::new(), String::new(), "test");
        tree.seed_study("ST".into(), String::new(), String::new(), false, true);
        tree.seed_series("ST", "A".into(), "CT".into(), String::new(), true, true);
        tree.apply_msgs([ScopeFetchMsg::InstancesFound {
            study_uid: "ST".into(),
            series_uid: "A".into(),
            instances: vec![InstanceSeed {
                sop_uid: "A.1".into(),
                sop_class_uid: String::new(),
                instance_number: "1".into(),
            }],
        }]);
        let spec = tree.to_trans_move_spec(String::new());
        let StudySeries::Only(series) = &spec.studies[0].series else {
            panic!("the study's other series are unknown");
        };
        assert!(matches!(series[0].instances, SeriesInstances::All { .. }));
    }

    /// A series whose instance query failed lists nothing, so even "checked"
    /// it cannot stand for the whole series.
    #[test]
    fn an_unlisted_series_is_not_sent_whole() {
        let mut tree = ScopeTree::new(String::new(), String::new(), "test");
        tree.seed_study("ST".into(), String::new(), String::new(), true, true);
        tree.apply_msgs([
            ScopeFetchMsg::SeriesFound {
                study_uid: "ST".into(),
                series: vec![SeriesSeed {
                    series_uid: "A".into(),
                    modality: "CT".into(),
                    description: String::new(),
                }],
            },
            ScopeFetchMsg::QueryError("instances for A".into()),
            ScopeFetchMsg::QueryDone,
        ]);
        assert!(tree.to_trans_move_spec(String::new()).studies.is_empty());
    }

    #[test]
    fn checked_subset_retrieves_exactly_the_checked_instances() {
        let mut tree = queried_tree(&[("A", 3), ("B", 1)]);
        uncheck(&mut tree, "A.1");
        uncheck(&mut tree, "B.1");
        let (subset, scope) = tree.checked_subset("zip");
        let ScopeSpec::Instances(items) = scope else {
            panic!("expected an instance scope");
        };
        let uids: Vec<&str> = items.iter().map(|(_, _, sop, _)| sop.as_str()).collect();
        assert_eq!(uids, ["A.2", "A.3"]);
        assert_eq!(subset.selection_counts().0, 2);
        assert_eq!(subset.checked_series_count(), 1);
    }

    fn series_with_numbers(numbers: &[&str]) -> SeriesNode {
        SeriesNode {
            series_uid: "S".into(),
            modality: String::new(),
            description: String::new(),
            instances: numbers
                .iter()
                .enumerate()
                .map(|(k, n)| InstanceNode {
                    sop_uid: format!("S.{k}"),
                    sop_class_uid: String::new(),
                    instance_number: (*n).into(),
                    checked: true,
                    available: false,
                    path: None,
                    error: None,
                    note: None,
                })
                .collect(),
            loading: false,
            listed: true,
            open: true,
            desired_check: true,
            anchor: None,
            note: None,
        }
    }

    fn flags(s: &SeriesNode) -> Vec<bool> {
        s.instances.iter().map(|i| i.checked).collect()
    }

    #[test]
    fn display_order_is_by_instance_number() {
        let s = series_with_numbers(&["3", "1", "x", "2"]);
        assert_eq!(display_order(&s.instances), [1, 3, 0, 2]);
    }

    #[test]
    fn shift_click_sets_the_shown_range() {
        // Stored 3,1,4,2 → shown 1,2,3,4 (stored indices 1,3,0,2).
        let mut s = series_with_numbers(&["3", "1", "4", "2"]);
        let order = display_order(&s.instances);
        // Plain click on #1 sets the anchor.
        click_instance(&mut s, &order, 1, false, false);
        assert_eq!(flags(&s), [true, false, true, true]);
        // Shift-click on #3: #1..#3 are cleared, #4 is not.
        click_instance(&mut s, &order, 0, false, true);
        assert_eq!(flags(&s), [false, false, true, false]);
        // The anchor moved to #3; Shift-click on #4 back to checked.
        click_instance(&mut s, &order, 2, true, true);
        assert_eq!(flags(&s), [true, false, true, false]);
    }

    #[test]
    fn shift_click_without_anchor_is_a_plain_click() {
        let mut s = series_with_numbers(&["1", "2", "3"]);
        let order = display_order(&s.instances);
        click_instance(&mut s, &order, 2, false, true);
        assert_eq!(flags(&s), [true, true, false]);
    }
}
