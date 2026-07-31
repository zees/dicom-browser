//! "Delete" / "Delete tree" confirmation tab.
//!
//! Opened from the tree-view context menu (filesystem and DICOMweb backends).
//! It shows the instances that would be removed as a prunable tri-state
//! checkbox tree. The set is enumerated on a background thread — either the
//! hierarchy scope of the selected node, or the transitive reference closure
//! of a selected instance (filesystem only) — and delivered via
//! [`DeleteTab::set_result`]. The user prunes the selection and presses
//! **Delete selected**; what that physically does (recycle bin vs. permanent
//! server-side delete) depends on the backend's [`RemovalMode`].

use std::collections::HashSet;
use std::sync::mpsc::Receiver;

use egui::{Color32, RichText, Ui};

use crate::backend::delete::{CoverLevel, DeleteTarget, RemovalMode};

/// Everything the delete worker needs once the user confirms: the checked
/// targets, the full enumerated set they were selected from (for coalescing
/// per-level requests), and the scope's cover ceiling.
pub struct ConfirmedDelete {
    pub checked: Vec<DeleteTarget>,
    pub all: Vec<DeleteTarget>,
    pub max_cover: CoverLevel,
}

/// Colour for shared-reference warnings (amber).
const WARN_COLOR: Color32 = Color32::from_rgb(230, 160, 70);

// ---------------------------------------------------------------------------
// Messages from the background delete worker (see app::delete_worker)
// ---------------------------------------------------------------------------

pub enum DeleteMsg {
    /// Files processed so far.
    Progress { done: usize, total: usize },
    /// Deletion finished: counts of removed and failed instances, plus why the
    /// failed ones failed (distinct messages — a whole batch usually shares one
    /// cause, e.g. a server that answers 405 to every request).
    Done {
        deleted: usize,
        failed: usize,
        reasons: Vec<String>,
    },
    /// Deletion failed before it could complete.
    Error(String),
}

// ---------------------------------------------------------------------------
// Tree model
// ---------------------------------------------------------------------------

struct InstanceNode {
    sop_uid: String,
    instance_number: String,
    /// User selection (source of truth; parent states are derived).
    checked: bool,
    /// Still referenced by data outside this deletion tree; deleting it may
    /// corrupt that data. De-selected by default.
    shared: bool,
}

struct SeriesNode {
    series_uid: String,
    modality: String,
    description: String,
    instances: Vec<InstanceNode>,
    open: bool,
}

struct StudyNode {
    study_uid: String,
    date: String,
    description: String,
    series: Vec<SeriesNode>,
    open: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tri {
    Unchecked,
    Partial,
    Checked,
}

fn series_tri(s: &SeriesNode) -> Tri {
    if s.instances.is_empty() {
        return Tri::Unchecked;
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

fn study_tri(st: &StudyNode) -> Tri {
    if st.series.is_empty() {
        return Tri::Unchecked;
    }
    let mut all_checked = true;
    let mut all_unchecked = true;
    for s in &st.series {
        match series_tri(s) {
            Tri::Checked => all_unchecked = false,
            Tri::Unchecked => all_checked = false,
            Tri::Partial => {
                all_checked = false;
                all_unchecked = false;
            }
        }
    }
    tri_from(all_checked, all_unchecked)
}

fn patient_tri(studies: &[StudyNode]) -> Tri {
    if studies.is_empty() {
        return Tri::Unchecked;
    }
    let mut all_checked = true;
    let mut all_unchecked = true;
    for st in studies {
        match study_tri(st) {
            Tri::Checked => all_unchecked = false,
            Tri::Unchecked => all_checked = false,
            Tri::Partial => {
                all_checked = false;
                all_unchecked = false;
            }
        }
    }
    tri_from(all_checked, all_unchecked)
}

fn tri_from(all_checked: bool, all_unchecked: bool) -> Tri {
    if all_checked {
        Tri::Checked
    } else if all_unchecked {
        Tri::Unchecked
    } else {
        Tri::Partial
    }
}

fn set_series_checked(s: &mut SeriesNode, val: bool) {
    for i in &mut s.instances {
        i.checked = val;
    }
}

fn set_study_checked(st: &mut StudyNode, val: bool) {
    for s in &mut st.series {
        set_series_checked(s, val);
    }
}

// ---------------------------------------------------------------------------
// Delete progress / status
// ---------------------------------------------------------------------------

enum DeleteState {
    /// Waiting for the user to confirm.
    Idle,
    /// Deletion in flight.
    Running { done: usize, total: usize },
    /// Deletion finished.
    Done {
        deleted: usize,
        failed: usize,
        reasons: Vec<String>,
    },
    /// Deletion failed.
    Error(String),
}

// ---------------------------------------------------------------------------
// Tab
// ---------------------------------------------------------------------------

pub struct DeleteTab {
    /// Long label shown on tab hover.
    pub context_label: String,
    patient_name: String,
    patient_id: String,
    studies: Vec<StudyNode>,
    /// The enumerated delete set as delivered by the backend; the checkbox
    /// tree addresses into it by SOP Instance UID.
    targets: Vec<DeleteTarget>,
    removal_mode: RemovalMode,
    max_cover: CoverLevel,

    /// True until the delete set has been enumerated on the worker thread.
    computing: bool,
    /// Set when the enumeration failed; shown in place of the tree, which would
    /// otherwise be empty for no visible reason.
    enumeration_error: Option<String>,
    delete_state: DeleteState,
    rx: Option<Receiver<DeleteMsg>>,
}

impl DeleteTab {
    pub fn new(
        context_label: String,
        patient_name: String,
        patient_id: String,
        removal_mode: RemovalMode,
        max_cover: CoverLevel,
    ) -> Self {
        Self {
            context_label,
            patient_name,
            patient_id,
            studies: Vec::new(),
            targets: Vec::new(),
            removal_mode,
            max_cover,
            computing: true,
            enumeration_error: None,
            delete_state: DeleteState::Idle,
            rx: None,
        }
    }

    /// Take the enumeration outcome: either populate the tree from the delete
    /// set, or record the error to show in its place.
    pub fn set_result(&mut self, result: Result<Vec<DeleteTarget>, String>) {
        self.computing = false;
        match result {
            Ok(targets) => self.set_targets(targets),
            Err(e) => self.enumeration_error = Some(e),
        }
    }

    /// Populate the tree from the enumerated delete set. Everything is checked by
    /// default; studies are expanded, series collapsed to keep large sets compact.
    fn set_targets(&mut self, targets: Vec<DeleteTarget>) {
        for t in &targets {
            let st = match self
                .studies
                .iter_mut()
                .position(|s| s.study_uid == t.study_instance_uid)
            {
                Some(idx) => &mut self.studies[idx],
                None => {
                    self.studies.push(StudyNode {
                        study_uid: t.study_instance_uid.clone(),
                        date: t.study_date.clone(),
                        description: t.study_description.clone(),
                        series: Vec::new(),
                        open: true,
                    });
                    self.studies.last_mut().unwrap()
                }
            };
            let s = match st
                .series
                .iter_mut()
                .position(|s| s.series_uid == t.series_instance_uid)
            {
                Some(idx) => &mut st.series[idx],
                None => {
                    st.series.push(SeriesNode {
                        series_uid: t.series_instance_uid.clone(),
                        modality: t.modality.clone(),
                        description: t.series_description.clone(),
                        instances: Vec::new(),
                        open: false,
                    });
                    st.series.last_mut().unwrap()
                }
            };
            if s.instances.iter().any(|i| i.sop_uid == t.sop_instance_uid) {
                continue;
            }
            // Shared dependencies are shown but de-selected by default so the
            // user must consciously opt in to a potentially corrupting delete.
            s.instances.push(InstanceNode {
                sop_uid: t.sop_instance_uid.clone(),
                instance_number: t.instance_number.clone(),
                checked: !t.shared,
                shared: t.shared,
            });
        }
        self.targets = targets;
        self.computing = false;
    }

    /// Attach the receiver for the running delete's progress messages.
    pub fn receive_results(&mut self, rx: Receiver<DeleteMsg>) {
        self.rx = Some(rx);
    }

    // ── Message handling ──────────────────────────────────────────────────

    fn poll(&mut self, ctx: &egui::Context) {
        let mut msgs = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(m) => msgs.push(m),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        for m in msgs {
            match m {
                DeleteMsg::Progress { done, total } => {
                    self.delete_state = DeleteState::Running { done, total };
                }
                DeleteMsg::Done {
                    deleted,
                    failed,
                    reasons,
                } => {
                    self.delete_state = DeleteState::Done {
                        deleted,
                        failed,
                        reasons,
                    };
                }
                DeleteMsg::Error(e) => self.delete_state = DeleteState::Error(e),
            }
        }
        if disconnected {
            self.rx = None;
        }
        if matches!(self.delete_state, DeleteState::Running { .. }) {
            ctx.request_repaint();
        }
    }

    // ── Counts / selection ────────────────────────────────────────────────

    /// (total instances, checked instances).
    fn counts(&self) -> (usize, usize) {
        let mut total = 0;
        let mut checked = 0;
        for st in &self.studies {
            for s in &st.series {
                for i in &s.instances {
                    total += 1;
                    if i.checked {
                        checked += 1;
                    }
                }
            }
        }
        (total, checked)
    }

    /// (total shared instances, currently-checked shared instances).
    fn shared_counts(&self) -> (usize, usize) {
        let mut total = 0;
        let mut checked = 0;
        for i in self
            .studies
            .iter()
            .flat_map(|st| &st.series)
            .flat_map(|s| &s.instances)
            .filter(|i| i.shared)
        {
            total += 1;
            if i.checked {
                checked += 1;
            }
        }
        (total, checked)
    }

    /// The checked subset of the enumerated targets. Consumes each SOP UID
    /// once so duplicates in `targets` cannot inflate the delete set.
    fn collect_checked(&self) -> Vec<DeleteTarget> {
        let mut checked_sops: HashSet<&str> = HashSet::new();
        for st in &self.studies {
            for s in &st.series {
                for i in &s.instances {
                    if i.checked {
                        checked_sops.insert(i.sop_uid.as_str());
                    }
                }
            }
        }
        self.targets
            .iter()
            .filter(|t| checked_sops.remove(t.sop_instance_uid.as_str()))
            .cloned()
            .collect()
    }

    // ── Rendering ─────────────────────────────────────────────────────────

    /// Render the tab. Returns the confirmed delete request when the user
    /// presses **Delete selected** (the caller then spawns the delete worker);
    /// `None` otherwise.
    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<ConfirmedDelete> {
        self.poll(ui.ctx());

        ui.horizontal(|ui| {
            ui.strong("Delete");
            ui.weak(&self.context_label);
        });
        ui.add_space(2.0);

        if self.computing {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label("Computing scope…");
            });
            ui.ctx().request_repaint();
            return None;
        }

        if let Some(e) = &self.enumeration_error {
            let msg = format!("Could not determine what to delete: {e}");
            ui.label(RichText::new(msg).color(Color32::RED));
            return None;
        }

        if self.targets.is_empty() {
            ui.label(
                RichText::new(format!(
                    "Nothing to delete — no instances found for {}.",
                    self.context_label
                ))
                .italics(),
            );
            return None;
        }

        let (total, checked) = self.counts();
        let editable = matches!(self.delete_state, DeleteState::Idle);
        let mut confirmed: Option<ConfirmedDelete> = None;

        // ── Action toolbar ─────────────────────────────────────────────────
        ui.horizontal(|ui| {
            let can_delete = editable && checked > 0;
            let resp = ui
                .add_enabled(
                    can_delete,
                    egui::Button::new(RichText::new("🗑 Delete selected").color(Color32::WHITE))
                        .fill(Color32::from_rgb(150, 50, 50)),
                )
                .on_disabled_hover_text(if !editable {
                    "Deletion already in progress"
                } else {
                    "Select at least one instance"
                });
            if resp.clicked() {
                let checked_targets = self.collect_checked();
                self.delete_state = DeleteState::Running {
                    done: 0,
                    total: checked_targets.len(),
                };
                confirmed = Some(ConfirmedDelete {
                    checked: checked_targets,
                    all: self.targets.clone(),
                    max_cover: self.max_cover,
                });
            }
            ui.separator();
            ui.label(format!("Selected: {checked} / {total} instance(s)"));
        });

        let notice = match self.removal_mode {
            RemovalMode::RecycleBin => "Selected instances are moved to the Recycle Bin.",
            RemovalMode::RemoteArchive => {
                "Selected instances are permanently deleted from the server — \
                 this cannot be undone."
            }
        };
        ui.label(
            RichText::new(notice)
                .italics()
                .color(Color32::from_rgb(180, 180, 120)),
        );

        let (shared_total, checked_shared) = self.shared_counts();
        if shared_total > 0 {
            // Some instances in this tree are still referenced by data outside it.
            ui.label(
                RichText::new(format!(
                    "⚠ {shared_total} instance(s) are still referenced by data outside this tree \
                     and were de-selected by default. Select them only if you also want to delete \
                     that shared data — doing so may corrupt it."
                ))
                .color(WARN_COLOR),
            );
            if checked_shared > 0 {
                ui.label(
                    RichText::new(format!(
                        "⚠ {checked_shared} shared instance(s) are currently selected for deletion."
                    ))
                    .strong()
                    .color(WARN_COLOR),
                );
            }
        }

        match &self.delete_state {
            DeleteState::Idle => {}
            DeleteState::Running { done, total } => {
                let frac = if *total == 0 {
                    0.0
                } else {
                    *done as f32 / *total as f32
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("Deleting: {done} / {total}"))
                        .animate(true),
                );
            }
            DeleteState::Done {
                deleted,
                failed,
                reasons,
            } => {
                if *failed == 0 {
                    let msg = match self.removal_mode {
                        RemovalMode::RecycleBin => {
                            format!("✔ Moved {deleted} instance(s) to the Recycle Bin.")
                        }
                        RemovalMode::RemoteArchive => {
                            format!("✔ Deleted {deleted} instance(s) from the server.")
                        }
                    };
                    ui.label(RichText::new(msg).color(Color32::from_rgb(120, 200, 120)));
                } else {
                    ui.label(
                        RichText::new(format!(
                            "Deleted {deleted} instance(s); {failed} could not be deleted."
                        ))
                        .color(Color32::from_rgb(220, 180, 80)),
                    );
                    // Without the reason a failed delete is indistinguishable
                    // from a bug in this app — a server with deletion switched
                    // off answers every request the same way.
                    for reason in reasons {
                        ui.label(RichText::new(format!("• {reason}")).color(Color32::RED));
                    }
                }
            }
            DeleteState::Error(e) => {
                ui.label(RichText::new(format!("Delete failed: {e}")).color(Color32::RED));
            }
        }

        ui.separator();

        // ── Selection tree ─────────────────────────────────────────────────
        egui::ScrollArea::vertical()
            .id_salt("delete_tree")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Self::show_tree(
                    ui,
                    &mut self.studies,
                    &self.patient_name,
                    &self.patient_id,
                    editable,
                );
            });

        confirmed
    }

    /// Render the checkbox tree. Free function over the fields it needs so the
    /// egui closures borrow disjoint data rather than all of `self`.
    #[allow(clippy::needless_range_loop)]
    fn show_tree(
        ui: &mut Ui,
        studies: &mut [StudyNode],
        patient_name: &str,
        patient_id: &str,
        editable: bool,
    ) {
        // ── Patient row ────────────────────────────────────────────────────
        ui.horizontal(|ui| {
            let tri = patient_tri(studies);
            if let Some(val) = tri_checkbox(ui, tri, editable) {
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
            ui.indent(("del_stu", si), |ui| {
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
                    if let Some(val) = tri_checkbox(ui, stu_tri, editable) {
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
                });

                if !studies[si].open {
                    return;
                }

                for ri in 0..studies[si].series.len() {
                    // ── Series row ─────────────────────────────────────────
                    let ser_tri = series_tri(&studies[si].series[ri]);
                    let ser_open = studies[si].series[ri].open;
                    ui.indent(("del_ser", si, ri), |ui| {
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
                            if let Some(val) = tri_checkbox(ui, ser_tri, editable) {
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
                        });

                        if !studies[si].series[ri].open {
                            return;
                        }

                        for ii in 0..studies[si].series[ri].instances.len() {
                            // ── Instance row ───────────────────────────────
                            ui.indent(("del_inst", si, ri, ii), |ui| {
                                ui.horizontal(|ui| {
                                    let inst = &mut studies[si].series[ri].instances[ii];
                                    let mut checked = inst.checked;
                                    let cb = ui.add_enabled(
                                        editable,
                                        egui::Checkbox::without_text(&mut checked),
                                    );
                                    if cb.clicked() {
                                        inst.checked = checked;
                                    }
                                    let inst = &studies[si].series[ri].instances[ii];
                                    let uid_tail = {
                                        let u = &inst.sop_uid;
                                        &u[u.len().saturating_sub(12)..]
                                    };
                                    if inst.shared {
                                        ui.label(
                                            RichText::new(format!(
                                                "⚠ 🖼 #{} […{}]",
                                                inst.instance_number, uid_tail
                                            ))
                                            .color(WARN_COLOR),
                                        )
                                        .on_hover_text(
                                            format!(
                                                "{}\nStill referenced by data outside this tree — \
                                             deleting it may corrupt that data.",
                                                inst.sop_uid
                                            ),
                                        );
                                    } else {
                                        ui.label(format!(
                                            "🖼 #{} […{}]",
                                            inst.instance_number, uid_tail
                                        ))
                                        .on_hover_text(&inst.sop_uid);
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

// ---------------------------------------------------------------------------
// Tri-state checkbox helper
// ---------------------------------------------------------------------------

/// Render a tri-state checkbox. Returns `Some(new_value)` when clicked: a click
/// on a fully-checked box clears it; a click on an unchecked or partial box
/// selects everything below. Disabled (no click) when `editable` is false.
fn tri_checkbox(ui: &mut Ui, state: Tri, editable: bool) -> Option<bool> {
    let mut checked = matches!(state, Tri::Checked);
    let resp = ui.add_enabled(
        editable,
        egui::Checkbox::without_text(&mut checked).indeterminate(matches!(state, Tri::Partial)),
    );
    if resp.clicked() { Some(checked) } else { None }
}
