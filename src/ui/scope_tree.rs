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
//! Instance selection is the source of truth; the Series/Study/Patient states
//! are always derived from it, so a partially-checked parent can never
//! disagree with its children.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use egui::{Color32, RichText, Ui};

use crate::backend::scope_fetch::ScopeFetchMsg;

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
}

struct SeriesNode {
    series_uid: String,
    modality: String,
    description: String,
    instances: Vec<InstanceNode>,
    /// Instances are still being queried.
    loading: bool,
    open: bool,
    /// Check value applied to instances that arrive later.
    desired_check: bool,
}

struct StudyNode {
    study_uid: String,
    date: String,
    description: String,
    series: Vec<SeriesNode>,
    /// Series are still being queried.
    loading: bool,
    open: bool,
    desired_check: bool,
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
            id_salt,
        }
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
            open,
            desired_check: true,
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
                open,
                desired_check,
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
            });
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
                            open: false,
                            desired_check,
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

        // ── Patient row ────────────────────────────────────────────────────
        ui.horizontal(|ui| {
            let tri = patient_tri(studies);
            if let Some(val) = tri_checkbox(ui, tri) {
                for st in studies.iter_mut() {
                    set_study_checked(st, val);
                }
            }
            ui.label(RichText::new(format!("👤 {patient_name} [{patient_id}]")).strong());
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
                            ui.label(label);
                            if s.loading {
                                ui.add(egui::Spinner::new().size(12.0));
                            }
                        });

                        if !studies[si].series[ri].open {
                            return;
                        }

                        for ii in 0..studies[si].series[ri].instances.len() {
                            // ── Instance row ───────────────────────────────
                            ui.indent((salt, "inst", si, ri, ii), |ui| {
                                ui.horizontal(|ui| {
                                    let inst = &mut studies[si].series[ri].instances[ii];
                                    let mut checked = inst.checked;
                                    if ui.add(egui::Checkbox::without_text(&mut checked)).clicked()
                                    {
                                        inst.checked = checked;
                                    }
                                    let inst = &studies[si].series[ri].instances[ii];
                                    let uid_tail = {
                                        let u = &inst.sop_uid;
                                        &u[u.len().saturating_sub(12)..]
                                    };
                                    let label =
                                        format!("🖼 #{} […{}]", inst.instance_number, uid_tail);
                                    let color = if inst.available {
                                        AVAILABLE_COLOR
                                    } else {
                                        MISSING_COLOR
                                    };
                                    let resp = ui.label(RichText::new(label).color(color));
                                    if let Some(err) = &inst.error {
                                        ui.label(RichText::new("⚠").color(Color32::RED))
                                            .on_hover_text(err);
                                    } else if inst.available {
                                        resp.on_hover_text(&inst.sop_uid);
                                    } else {
                                        resp.on_hover_text("Not yet retrieved");
                                    }
                                });
                            });
                        }
                    });
                }
            });
        }
    }
}
