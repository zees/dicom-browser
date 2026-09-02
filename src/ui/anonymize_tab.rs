//! "Anonymize…" tab (plan-33 §9).
//!
//! Opened from the tree-view context menu on any level of the DICOM hierarchy.
//! Like *Create Zip file…* it shows the scope as a checkbox tree filled by
//! [`crate::app::scope_fetch_worker`] while the instances are retrieved into a
//! temporary folder; unlike it, the settings above the tree describe a
//! de-identification job ([`DeidConfig`]) rather than an archive layout.
//!
//! What lives here is the settings surface, the destination choice and the
//! progress display. The transform itself is
//! [`crate::dicomhelper::deident::Deidentifier`], and the job that drives it is
//! `app::anonymize_worker` — the tab hands the app an [`AnonymizeRequest`] and
//! never touches a DICOM file itself.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use egui::{Color32, RichText, Ui};

use crate::app::TempDirGuard;
use crate::backend::scope_fetch::ScopeFetchMsg;
use crate::dicomhelper::deident::{
    BirthDateMode, DateMode, DeidConfig, Preset, PrivateMode, ReplaceMode, UidMode, rules,
};
use crate::ui::scope_tree::ScopeTree;

/// Row-id prefix for this tab's scope tree.
pub const SCOPE_TREE_SALT: &str = "anonymize";

const WARN_COLOR: Color32 = Color32::from_rgb(230, 160, 70);
const OK_COLOR: Color32 = Color32::from_rgb(120, 200, 120);

// ---------------------------------------------------------------------------
// Destination
// ---------------------------------------------------------------------------

/// Where the de-identified objects go (plan-33 §9.3).
///
/// Which of these are offered depends on the source: a folder connection can
/// have its files replaced, a remote one cannot. **None is ever pre-selected** —
/// one of them destroys the source data, and a default that can do that by
/// accident is not a default worth having.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// Overwrite the files the job read. Folder sources only, full scope only,
    /// and only after an explicit confirmation.
    ReplaceOriginals,
    /// Write a fresh tree under this root.
    Folder(PathBuf),
    /// Write one zip archive.
    Zip(PathBuf),
}

impl Destination {
    fn label(&self) -> String {
        match self {
            Destination::ReplaceOriginals => "Replace the originals".to_owned(),
            Destination::Folder(p) => format!("Folder: {}", p.display()),
            Destination::Zip(p) => format!("Zip: {}", p.display()),
        }
    }

    fn is_replace(&self) -> bool {
        matches!(self, Destination::ReplaceOriginals)
    }
}

/// Which destinations the tab offers, decided by what the browser tab is
/// connected to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// A local folder — its files can be replaced in place.
    Folder,
    /// A DIMSE / DICOMweb / FHIR connection — output goes to local disk only.
    Connection,
}

// ---------------------------------------------------------------------------
// Request handed to the app
// ---------------------------------------------------------------------------

/// One instance to de-identify: where its retrieved copy is, and the hierarchy
/// it came from (the worker needs the latter to find the original file when the
/// destination is [`Destination::ReplaceOriginals`], and to build folder names).
#[derive(Debug, Clone)]
pub struct AnonymizeItem {
    pub study_uid: String,
    pub series_uid: String,
    /// Kept because the output folder name uses it — it is not a descriptor the
    /// profile removes.
    pub modality: String,
    pub sop_uid: String,
    /// The retrieved copy in the tab's temp folder.
    pub path: PathBuf,
}

/// Everything `app::anonymize_worker` needs once the user confirms.
pub struct AnonymizeRequest {
    pub config: DeidConfig,
    pub destination: Destination,
    pub items: Vec<AnonymizeItem>,
    /// Earliest StudyDate in the scope — `DateMode::ShiftToAnchor` resolves
    /// against it, and only the tab knows the whole scope.
    pub earliest_study_date: Option<String>,
    /// Original patient id, which seeds `DateMode::ShiftRandom`.
    pub patient_id: String,
    /// Keeps the temp folder holding `items[..].path` alive for as long as the
    /// worker runs, even if the tab is closed mid-job.
    pub temp_guard: Arc<TempDirGuard>,
}

// ---------------------------------------------------------------------------
// Progress
// ---------------------------------------------------------------------------

/// Worker → tab progress.
pub enum AnonMsg {
    Progress {
        done: usize,
        total: usize,
    },
    /// One instance finished; `changed` is how many attributes were acted on.
    /// The instance is not named: progress is counted, and the failures that
    /// need identifying carry their UID in [`AnonMsg::InstanceError`].
    InstanceDone { changed: usize },
    InstanceError {
        sop_uid: String,
        error: String,
    },
    /// The whole job finished.
    Done {
        written: usize,
        failed: usize,
        notes: Vec<String>,
        destination: String,
    },
    Error(String),
}

enum RunStatus {
    Idle,
    Running { done: usize, total: usize },
    Done { written: usize, failed: usize, destination: String },
    Error(String),
}

// ---------------------------------------------------------------------------
// Tab
// ---------------------------------------------------------------------------

pub struct AnonymizeTab {
    /// Long label shown on tab hover.
    pub context_label: String,
    /// The scope, its selection, and the progress of the fetch filling it.
    tree: ScopeTree,
    source: SourceKind,
    /// Archive root of a folder connection, so *another folder* can refuse to
    /// target it: writing anonymized copies beside the originals leaves the
    /// same patient in the tree twice, once identified and once not, and the
    /// wrong one gets sent (plan-33 §9.3).
    archive_root: Option<PathBuf>,
    /// Set when the operator picks a folder that is the archive root.
    folder_refused: Option<String>,

    config: DeidConfig,
    /// The rules editor's text. `config.rules` is derived from it on every
    /// edit, together with the parse errors shown beside it.
    rules_text: String,
    rule_errors: Vec<rules::RuleError>,

    /// Chosen output. `None` until the operator picks one — see [`Destination`].
    destination: Option<Destination>,
    /// Set once the replace confirmation has been given for the current run.
    replace_confirmed: bool,
    confirm_open: bool,

    rx: Option<Receiver<ScopeFetchMsg>>,
    run_rx: Option<Receiver<AnonMsg>>,
    status: RunStatus,
    /// Notes the engine could not act on (bad rule paths, unparsable dates).
    notes: Vec<String>,
    /// Attributes acted on across the whole job, summed from the per-instance
    /// reports — the headline number that says the job did something.
    attrs_changed: usize,
    errors: Vec<String>,

    /// Shared handle to the temp folder; removed once both this and the worker
    /// have released it.
    temp_guard: Arc<TempDirGuard>,
    /// Set on drop so the background fetch stops early.
    cancel: Arc<AtomicBool>,
}

impl AnonymizeTab {
    pub fn new(
        context_label: String,
        tree: ScopeTree,
        source: SourceKind,
        archive_root: Option<PathBuf>,
        temp_guard: Arc<TempDirGuard>,
        cancel: Arc<AtomicBool>,
        rx: Receiver<ScopeFetchMsg>,
    ) -> Self {
        let config = DeidConfig::default();
        Self {
            context_label,
            tree,
            source,
            archive_root,
            folder_refused: None,
            rules_text: String::new(),
            rule_errors: Vec::new(),
            config,
            destination: None,
            replace_confirmed: false,
            confirm_open: false,
            rx: Some(rx),
            run_rx: None,
            status: RunStatus::Idle,
            notes: Vec::new(),
            attrs_changed: 0,
            errors: Vec::new(),
            temp_guard,
            cancel,
        }
    }

    /// Hand the tab the channel the worker reports on.
    pub fn set_run_channel(&mut self, rx: Receiver<AnonMsg>, total: usize) {
        self.run_rx = Some(rx);
        self.status = RunStatus::Running { done: 0, total };
        self.notes.clear();
        self.errors.clear();
        self.attrs_changed = 0;
    }

    // ── Message handling ──────────────────────────────────────────────────

    fn poll(&mut self, ctx: &egui::Context) {
        let mut msgs = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(msg) => msgs.push(msg),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        self.tree.apply_msgs(msgs);
        if disconnected {
            self.tree.mark_fetch_finished();
            self.rx = None;
        }

        let mut run_disconnected = false;
        if let Some(rx) = &self.run_rx {
            loop {
                match rx.try_recv() {
                    Ok(AnonMsg::Progress { done, total }) => {
                        self.status = RunStatus::Running { done, total };
                    }
                    Ok(AnonMsg::InstanceDone { changed }) => {
                        self.attrs_changed += changed;
                    }
                    Ok(AnonMsg::InstanceError { sop_uid, error }) => {
                        self.errors.push(format!("{sop_uid}: {error}"));
                    }
                    Ok(AnonMsg::Done {
                        written,
                        failed,
                        notes,
                        destination,
                    }) => {
                        self.notes = notes;
                        self.status = RunStatus::Done {
                            written,
                            failed,
                            destination,
                        };
                        run_disconnected = true;
                    }
                    Ok(AnonMsg::Error(e)) => {
                        self.status = RunStatus::Error(e);
                        run_disconnected = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        run_disconnected = true;
                        break;
                    }
                }
            }
        }
        if run_disconnected {
            self.run_rx = None;
            // A run that replaced files invalidates the confirmation: the next
            // one must be confirmed again.
            self.replace_confirmed = false;
        }

        if !self.tree.retrieve_done() || matches!(self.status, RunStatus::Running { .. }) {
            ctx.request_repaint();
        }
    }

    // ── Gating ────────────────────────────────────────────────────────────

    fn is_running(&self) -> bool {
        matches!(self.status, RunStatus::Running { .. })
    }

    /// Replacing rewrites the archive, so it must cover the whole scope: a
    /// pruned subset would leave originals carrying PHI beside anonymized
    /// objects whose references no longer resolve (plan-33 §9.3).
    fn full_scope_selected(&self) -> bool {
        let (total, _) = self.tree.retrieval_counts();
        let (checked, _) = self.tree.selection_counts();
        total > 0 && checked == total
    }

    /// Why the run button is disabled, or `None` when it is enabled.
    fn blocked_reason(&self) -> Option<String> {
        if self.is_running() {
            return Some("A job is already running.".to_owned());
        }
        if !self.tree.retrieve_done() {
            return Some("Wait for all instances to be retrieved.".to_owned());
        }
        let (_, ready) = self.tree.selection_counts();
        if ready == 0 {
            return Some("Select at least one available instance.".to_owned());
        }
        if !self.rule_errors.is_empty() {
            return Some(format!(
                "{} rule line(s) do not parse.",
                self.rule_errors.len()
            ));
        }
        let Some(dest) = &self.destination else {
            return Some(
                "Choose an output destination — none is pre-selected, because one of \
                 them replaces the source data."
                    .to_owned(),
            );
        };
        if dest.is_replace() && !self.full_scope_selected() {
            return Some(
                "Replacing the originals covers the whole scope; clear the pruned \
                 selection or choose another destination."
                    .to_owned(),
            );
        }
        None
    }

    fn collect_items(&self) -> Vec<AnonymizeItem> {
        let mut items = Vec::new();
        self.tree.for_each_selected(|s| {
            items.push(AnonymizeItem {
                study_uid: s.study_uid.to_owned(),
                series_uid: s.series_uid.to_owned(),
                modality: s.modality.to_owned(),
                sop_uid: s.sop_uid.to_owned(),
                path: s.path.to_owned(),
            });
        });
        items
    }

    /// Earliest StudyDate across the whole scope, for `ShiftToAnchor`.
    fn earliest_study_date(&self) -> Option<String> {
        let mut earliest: Option<String> = None;
        self.tree.for_each_selected(|s| {
            let date = s.study_date.trim();
            if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
                return;
            }
            match &earliest {
                Some(cur) if cur.as_str() <= date => {}
                _ => earliest = Some(date.to_owned()),
            }
        });
        earliest
    }

    fn build_request(&self) -> AnonymizeRequest {
        AnonymizeRequest {
            config: self.config.clone(),
            destination: self
                .destination
                .clone()
                .expect("run button is gated on a destination"),
            items: self.collect_items(),
            earliest_study_date: self.earliest_study_date(),
            patient_id: self.tree.patient_id().to_owned(),
            temp_guard: Arc::clone(&self.temp_guard),
        }
    }

    // ── Rendering ─────────────────────────────────────────────────────────

    /// Returns the request when the operator starts a job this frame.
    pub fn show_inline(&mut self, ui: &mut Ui) -> Option<AnonymizeRequest> {
        self.poll(ui.ctx());
        let mut request = None;

        ui.horizontal(|ui| {
            ui.strong("Anonymize");
            ui.weak(&self.context_label);
        });
        ui.add_space(2.0);

        self.show_fetch_status(ui);
        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("anonymize_body")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.show_settings(ui);
                ui.separator();
                self.show_destination(ui);
                ui.separator();
                request = self.show_run_row(ui);
                self.show_status(ui);
                ui.separator();
                ui.label(RichText::new("Scope").strong());
                if self.destination.as_ref().is_some_and(|d| d.is_replace()) {
                    ui.label(
                        RichText::new(
                            "Replacing the originals always covers the whole scope — \
                             the selection is fixed.",
                        )
                        .color(WARN_COLOR),
                    );
                }
                self.tree.show(ui);
            });

        request
    }

    fn show_fetch_status(&mut self, ui: &mut Ui) {
        let (total, available) = self.tree.retrieval_counts();
        if !self.tree.query_done() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label("Querying hierarchy…");
            });
        }
        if !self.tree.retrieve_done() {
            let frac = if total == 0 {
                0.0
            } else {
                available as f32 / total as f32
            };
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(format!("Retrieving: {available} / {total} instances"))
                    .animate(true),
            );
        } else if available == total {
            ui.label(
                RichText::new(format!("All {total} instances available locally."))
                    .color(OK_COLOR),
            );
        } else {
            ui.label(
                RichText::new(format!(
                    "{available} / {total} instances available ({} failed to retrieve).",
                    total - available
                ))
                .color(WARN_COLOR),
            );
        }
        if !self.tree.query_errors().is_empty() {
            ui.label(
                RichText::new(format!(
                    "⚠ {} query problem(s) — some items may be missing.",
                    self.tree.query_errors().len()
                ))
                .color(WARN_COLOR),
            )
            .on_hover_text(self.tree.query_errors().join("\n"));
        }
    }

    // ── Settings ──────────────────────────────────────────────────────────

    fn show_settings(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Profile").strong());
            let current = self.config.preset;
            egui::ComboBox::from_id_salt("anon_preset")
                .selected_text(current.label())
                .width(280.0)
                .show_ui(ui, |ui| {
                    for preset in Preset::OFFERED {
                        if ui
                            .selectable_label(current == preset, preset.label())
                            .on_hover_text(preset.description())
                            .clicked()
                            && current != preset
                        {
                            self.config = DeidConfig::preset(preset);
                            self.rules_text.clear();
                            self.rule_errors.clear();
                        }
                    }
                    if current == Preset::Custom {
                        ui.separator();
                        ui.weak(Preset::Custom.label());
                    }
                });
            if self.config.preset == Preset::Pseudonymize {
                ui.label(RichText::new("⚠ not a PS3.15 profile").color(WARN_COLOR))
                    .on_hover_text(Preset::Pseudonymize.description());
            }
        });

        ui.add_space(4.0);
        egui::Grid::new("anon_settings")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                self.row_identity(ui);
                self.row_patient(ui);
                self.row_uids(ui);
                self.row_dates(ui);
                self.row_private(ui);
                self.row_other(ui);
            });

        ui.add_space(4.0);
        self.show_rules(ui);
    }

    /// Any edit below moves the config off its preset.
    fn touched(&mut self) {
        self.config.preset = Preset::Custom;
    }

    fn row_identity(&mut self, ui: &mut Ui) {
        ui.label("Identity");
        ui.vertical(|ui| {
            let mut name = self.config.patient_name.clone();
            if replace_mode_row(ui, "Patient Name", "anon_pn", &mut name, "ANONYMOUS") {
                self.config.patient_name = name;
                self.touched();
            }
            let mut id = self.config.patient_id.clone();
            if replace_mode_row(ui, "Patient ID", "anon_pid", &mut id, "ANON001") {
                self.config.patient_id = id;
                self.touched();
            }
            let mut other = self.config.other_ids;
            if ui
                .checkbox(
                    &mut other,
                    "Replace Accession Number / Study ID / other IDs",
                )
                .changed()
            {
                self.config.other_ids = other;
                self.touched();
            }
        });
        ui.end_row();
    }

    fn row_patient(&mut self, ui: &mut Ui) {
        ui.label("Patient");
        ui.vertical(|ui| {
            let mut retain = self.config.retain_patient_characteristics;
            if ui
                .checkbox(
                    &mut retain,
                    "Retain patient characteristics (sex, age, size, weight, …)",
                )
                .changed()
            {
                self.config.retain_patient_characteristics = retain;
                self.touched();
            }
            ui.horizontal(|ui| {
                ui.label("Birth date:");
                let mut mode = self.config.birth_date;
                let mut changed = false;
                changed |= ui
                    .radio_value(&mut mode, BirthDateMode::Remove, "Remove")
                    .changed();
                changed |= ui
                    .radio_value(&mut mode, BirthDateMode::YearOnly, "Year only")
                    .changed();
                changed |= ui.radio_value(&mut mode, BirthDateMode::Keep, "Keep").changed();
                if changed {
                    self.config.birth_date = mode;
                    self.touched();
                }
            });
        });
        ui.end_row();
    }

    fn row_uids(&mut self, ui: &mut Ui) {
        ui.label("UIDs");
        ui.vertical(|ui| {
            let is_remap = matches!(self.config.uids, UidMode::Remap { .. });
            ui.horizontal(|ui| {
                if ui.radio(is_remap, "Replace consistently").clicked() && !is_remap {
                    self.config.uids = UidMode::Remap { seed: None };
                    self.touched();
                }
                if is_remap {
                    let mut seed = match &self.config.uids {
                        UidMode::Remap { seed } => seed.clone().unwrap_or_default(),
                        UidMode::Retain => String::new(),
                    };
                    ui.label("seed:");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut seed)
                                .desired_width(140.0)
                                .hint_text("blank = random"),
                        )
                        .on_hover_text(
                            "The same seed maps the same UIDs to the same new values, so a \
                             follow-up study anonymized later still links up with this one.",
                        )
                        .changed()
                    {
                        self.config.uids = UidMode::Remap {
                            seed: (!seed.trim().is_empty()).then(|| seed.trim().to_owned()),
                        };
                        self.touched();
                    }
                }
            });
            ui.horizontal(|ui| {
                if ui.radio(!is_remap, "Retain UIDs").clicked() && is_remap {
                    self.config.uids = UidMode::Retain;
                    self.touched();
                }
                if !is_remap {
                    ui.label(
                        RichText::new("⚠ the copy keeps the original identity").color(WARN_COLOR),
                    );
                }
            });
        });
        ui.end_row();
    }

    fn row_dates(&mut self, ui: &mut Ui) {
        ui.label("Dates");
        ui.vertical(|ui| {
            let mut mode = self.config.dates;
            let mut changed = false;
            ui.horizontal(|ui| {
                changed |= ui.radio_value(&mut mode, DateMode::Remove, "Remove").changed();
                changed |= ui.radio_value(&mut mode, DateMode::Keep, "Keep (full dates)").changed();
            });
            ui.horizontal(|ui| {
                let mut days = match mode {
                    DateMode::ShiftFixed { days } => days,
                    _ => -3650,
                };
                let selected = matches!(mode, DateMode::ShiftFixed { .. });
                if ui.radio(selected, "Shift by").clicked() && !selected {
                    mode = DateMode::ShiftFixed { days };
                    changed = true;
                }
                if selected
                    && ui
                        .add(egui::DragValue::new(&mut days).speed(1.0).suffix(" days"))
                        .changed()
                {
                    mode = DateMode::ShiftFixed { days };
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                let selected = matches!(mode, DateMode::ShiftRandom { .. });
                let mut max_days = match mode {
                    DateMode::ShiftRandom { max_days } => max_days,
                    _ => 365,
                };
                if ui.radio(selected, "Shift randomly, max ±").clicked() && !selected {
                    mode = DateMode::ShiftRandom { max_days };
                    changed = true;
                }
                if selected
                    && ui
                        .add(
                            egui::DragValue::new(&mut max_days)
                                .speed(1.0)
                                .range(1..=36500)
                                .suffix(" days"),
                        )
                        .changed()
                {
                    mode = DateMode::ShiftRandom { max_days };
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                let selected = matches!(mode, DateMode::ShiftToAnchor { .. });
                let mut anchor = match mode {
                    DateMode::ShiftToAnchor { anchor } => {
                        String::from_utf8_lossy(&anchor).into_owned()
                    }
                    _ => "20000101".to_owned(),
                };
                if ui
                    .radio(selected, "Shift so the earliest study lands on")
                    .clicked()
                    && !selected
                {
                    mode = to_anchor(&anchor);
                    changed = true;
                }
                if selected
                    && ui
                        .add(
                            egui::TextEdit::singleline(&mut anchor)
                                .desired_width(90.0)
                                .hint_text("YYYYMMDD"),
                        )
                        .changed()
                {
                    mode = to_anchor(&anchor);
                    changed = true;
                }
            });
            if changed {
                self.config.dates = mode;
                self.touched();
            }
        });
        ui.end_row();
    }

    fn row_private(&mut self, ui: &mut Ui) {
        ui.label("Private");
        ui.horizontal(|ui| {
            let mut mode = self.config.private;
            let mut changed = false;
            changed |= ui
                .radio_value(&mut mode, PrivateMode::RemoveAll, "Remove all")
                .changed();
            changed |= ui
                .radio_value(&mut mode, PrivateMode::RetainSafe, "Retain safe private")
                .changed();
            changed |= ui
                .radio_value(&mut mode, PrivateMode::Retain, "Retain all")
                .changed();
            if mode == PrivateMode::Retain {
                ui.label(RichText::new("⚠ not a PS3.15 profile").color(WARN_COLOR));
            }
            if changed {
                self.config.private = mode;
                self.touched();
            }
        });
        ui.end_row();
    }

    fn row_other(&mut self, ui: &mut Ui) {
        ui.label("Other");
        ui.vertical(|ui| {
            let mut dev = self.config.retain_device_identity;
            let mut inst = self.config.retain_institution_identity;
            let mut clean = self.config.clean_descriptors;
            let mut changed = false;
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut dev, "Retain device identity").changed();
                changed |= ui
                    .checkbox(&mut inst, "Retain institution identity")
                    .changed();
            });
            changed |= ui
                .checkbox(&mut clean, "Clean descriptors")
                .on_hover_text(
                    "Carried into the provenance stamp. Real cleaning — replacing a \
                     descriptor with an equivalent that carries no identity — is out of \
                     scope, so this cannot keep a descriptor that would otherwise be \
                     removed.",
                )
                .changed();
            if changed {
                self.config.retain_device_identity = dev;
                self.config.retain_institution_identity = inst;
                self.config.clean_descriptors = clean;
                self.touched();
            }
        });
        ui.end_row();
    }

    fn show_rules(&mut self, ui: &mut Ui) {
        ui.collapsing("Custom attribute rules", |ui| {
            ui.label(
                RichText::new(
                    "One rule per line, applied after the profile so a rule always wins. \
                     `(gggg,eeee)->(gggg,eeee)=value` to add or modify, `-(gggg,eeee)` to \
                     delete; `:n` after a sequence step picks item n, otherwise every item.",
                )
                .weak(),
            );
            let resp = ui.add(
                egui::TextEdit::multiline(&mut self.rules_text)
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .code_editor()
                    .hint_text("(0008,1030)=Anonymized Study"),
            );
            if resp.changed() {
                let lines: Vec<String> =
                    self.rules_text.lines().map(|l| l.to_owned()).collect();
                let (_, errors) = rules::parse_all(&lines);
                self.rule_errors = errors;
                self.config.rules = lines;
                self.touched();
            }
            for err in &self.rule_errors {
                ui.label(RichText::new(format!("⚠ {err}")).color(Color32::RED));
            }
        });
    }

    // ── Destination ───────────────────────────────────────────────────────

    fn show_destination(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Output").strong());
        if self.destination.is_none() {
            ui.label(
                RichText::new(
                    "No destination is pre-selected: one of them replaces the source data.",
                )
                .weak(),
            );
        }

        if self.source == SourceKind::Folder {
            let selected = self
                .destination
                .as_ref()
                .is_some_and(|d| d.is_replace());
            if ui
                .radio(selected, "Replace the originals in this folder")
                .on_hover_text(
                    "Overwrites the files this job reads. The originals cannot be \
                     recovered, so it needs the whole scope and an explicit confirmation.",
                )
                .clicked()
                && !selected
            {
                self.destination = Some(Destination::ReplaceOriginals);
                self.replace_confirmed = false;
            }
        }

        ui.horizontal(|ui| {
            let selected = matches!(self.destination, Some(Destination::Folder(_)));
            let label = if self.source == SourceKind::Folder {
                "Another folder…"
            } else {
                "Download to folder…"
            };
            if ui.radio(selected, label).clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                match self.refuse_archive_root(&dir) {
                    Some(reason) => self.folder_refused = Some(reason),
                    None => {
                        self.folder_refused = None;
                        self.destination = Some(Destination::Folder(dir));
                    }
                }
            }
            if let Some(Destination::Folder(p)) = &self.destination {
                ui.weak(p.display().to_string());
            }
        });
        if let Some(reason) = &self.folder_refused {
            ui.label(RichText::new(format!("⚠ {reason}")).color(WARN_COLOR));
        }

        ui.horizontal(|ui| {
            let selected = matches!(self.destination, Some(Destination::Zip(_)));
            if ui.radio(selected, "Zip archive…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_file_name("anonymized.zip")
                    .add_filter("Zip archive", &["zip"])
                    .save_file()
            {
                self.destination = Some(Destination::Zip(path));
            }
            if let Some(Destination::Zip(p)) = &self.destination {
                ui.weak(p.display().to_string());
            }
        });
    }

    /// `Some(reason)` when `dir` is the archive this job reads from. Compared
    /// after canonicalization so `C:\data` and `C:\data\` are the same folder;
    /// if either path cannot be canonicalized the choice is allowed rather than
    /// refused on a guess.
    fn refuse_archive_root(&self, dir: &Path) -> Option<String> {
        let root = self.archive_root.as_ref()?;
        let (a, b) = (dir.canonicalize().ok()?, root.canonicalize().ok()?);
        (a == b).then(|| {
            "that is the folder this job reads from — writing anonymized copies              beside the originals leaves the same patient in the tree twice. Use              \"Replace the originals\" or pick a different folder."
                .to_owned()
        })
    }

    // ── Run ───────────────────────────────────────────────────────────────

    fn show_run_row(&mut self, ui: &mut Ui) -> Option<AnonymizeRequest> {
        let mut request = None;
        let blocked = self.blocked_reason();
        let (checked, ready) = self.tree.selection_counts();

        ui.horizontal(|ui| {
            let resp = ui.add_enabled(
                blocked.is_none(),
                egui::Button::new(RichText::new("🕶 Anonymize").strong()),
            );
            let resp = match &blocked {
                Some(reason) => resp.on_disabled_hover_text(reason),
                None => resp,
            };
            if resp.clicked() {
                if self
                    .destination
                    .as_ref()
                    .is_some_and(|d| d.is_replace() && !self.replace_confirmed)
                {
                    self.confirm_open = true;
                } else {
                    request = Some(self.build_request());
                }
            }
            ui.separator();
            ui.label(format!("Selected: {checked} instance(s)"));
            if checked != ready {
                ui.weak(format!("({ready} ready)"));
            }
            if let Some(dest) = &self.destination {
                ui.separator();
                ui.weak(dest.label());
            }
        });

        if let Some(reason) = &blocked
            && !self.is_running()
        {
            ui.label(RichText::new(reason).weak());
        }

        if self.confirm_open
            && let Some(confirmed) = self.show_confirm(ui)
        {
            self.confirm_open = false;
            if confirmed {
                self.replace_confirmed = true;
                request = Some(self.build_request());
            }
        }
        request
    }

    /// The replace confirmation. Returns `Some(true)` on confirm, `Some(false)`
    /// on cancel, `None` while it is still open.
    fn show_confirm(&mut self, ui: &mut Ui) -> Option<bool> {
        let (checked, _) = self.tree.selection_counts();
        let mut answer = None;
        egui::Window::new("Replace the originals?")
            .id(egui::Id::new("anon_confirm"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.label(
                    RichText::new(format!(
                        "{checked} file(s) in this folder connection will be overwritten \
                         with their de-identified versions."
                    ))
                    .strong(),
                );
                ui.label(
                    RichText::new(
                        "The originals cannot be recovered afterwards, and the output can \
                         no longer be compared against them. Make sure you have a copy if \
                         you need one.",
                    )
                    .color(WARN_COLOR),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(RichText::new("Replace the originals").color(Color32::RED))
                        .clicked()
                    {
                        answer = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(false);
                    }
                });
            });
        answer
    }

    fn show_status(&mut self, ui: &mut Ui) {
        match &self.status {
            RunStatus::Idle => {}
            RunStatus::Running { done, total } => {
                let frac = if *total == 0 {
                    0.0
                } else {
                    *done as f32 / *total as f32
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("De-identifying: {done} / {total}"))
                        .animate(true),
                );
            }
            RunStatus::Done {
                written,
                failed,
                destination,
            } => {
                let changed = self.attrs_changed;
                let text = if *failed == 0 {
                    format!(
                        "✔ {written} instance(s) written to {destination} —                          {changed} attribute(s) changed"
                    )
                } else {
                    format!(
                        "{written} instance(s) written to {destination}                          ({changed} attribute(s) changed); {failed} failed"
                    )
                };
                let color = if *failed == 0 { OK_COLOR } else { WARN_COLOR };
                ui.label(RichText::new(text).color(color));
            }
            RunStatus::Error(e) => {
                ui.label(RichText::new(format!("Anonymization failed: {e}")).color(Color32::RED));
            }
        }
        if !self.notes.is_empty() {
            ui.collapsing(format!("{} note(s) from the engine", self.notes.len()), |ui| {
                for note in &self.notes {
                    ui.label(RichText::new(note).weak());
                }
            });
        }
        if !self.errors.is_empty() {
            ui.collapsing(format!("{} error(s)", self.errors.len()), |ui| {
                for err in &self.errors {
                    ui.label(RichText::new(err).color(Color32::RED));
                }
            });
        }
    }
}

impl Drop for AnonymizeTab {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn to_anchor(text: &str) -> DateMode {
    let mut anchor = [b'0'; 8];
    for (slot, byte) in anchor.iter_mut().zip(text.bytes()) {
        *slot = byte;
    }
    DateMode::ShiftToAnchor { anchor }
}

/// One `Remove` / `Fixed(…)` row. Returns true when the value changed.
fn replace_mode_row(
    ui: &mut Ui,
    label: &str,
    id_salt: &str,
    mode: &mut ReplaceMode,
    hint: &str,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(format!("{label}:"));
        let is_remove = matches!(mode, ReplaceMode::Remove);
        if ui.radio(is_remove, "Remove").clicked() && !is_remove {
            *mode = ReplaceMode::Remove;
            changed = true;
        }
        let mut text = match mode {
            ReplaceMode::Fixed(v) => v.clone(),
            ReplaceMode::Remove => String::new(),
        };
        if ui.radio(!is_remove, "Replace with").clicked() && is_remove {
            *mode = ReplaceMode::Fixed(hint.to_owned());
            changed = true;
        }
        if !is_remove
            && ui
                .add(
                    egui::TextEdit::singleline(&mut text)
                        .id_salt(id_salt)
                        .desired_width(160.0)
                        .hint_text(hint),
                )
                .changed()
        {
            *mode = ReplaceMode::Fixed(text);
            changed = true;
        }
    });
    changed
}
