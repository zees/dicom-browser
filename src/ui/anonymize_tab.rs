//! "Modify / Anonymize…" tab (plan-33 §9, plan-56).
//!
//! Opened from the tree-view context menu on any level of the DICOM hierarchy.
//! Like *Create Zip file…* it shows the scope as a checkbox tree filled by
//! [`crate::app::scope_fetch_worker`] while the instances are retrieved into a
//! temporary folder; unlike it, the settings above the tree describe a job
//! ([`DeidConfig`]) — a bulk modification or a de-identification — rather
//! than an archive layout.
//!
//! What lives here is the settings surface, the destination choice and the
//! progress display. The transform itself is
//! [`crate::dicomhelper::deident::Deidentifier`], and the job that drives it is
//! `app::anonymize_worker` — the tab hands the app a [`TabRequest`] and never
//! touches a DICOM file itself.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};

use dicom_core::Tag;
use egui::{Color32, RichText, Ui};

use crate::app::{TabId, TempDirGuard};
use crate::backend::scope_fetch::ScopeFetchMsg;
use crate::dicomhelper::deident::{
    BirthDateMode, ChangeAction, ChangeRow, DateMode, DeidConfig, DeidProfiles, JobMode,
    NotWritten, Preset, PrivateMode, ReplaceMode, RunReport, UidMode, parse_job_rules, rules,
};
use crate::model::deface::{DefaceJob, DefaceSpec};
use crate::ui::attribute_lookup_dialog::AttributeLookupDialog;
use crate::ui::scope_tree::ScopeTree;
use dicom_dictionary_std::tags;

mod deface;
pub use deface::DefineRequest;

/// The hierarchy level the tab was opened on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScopeLevel {
    Instance,
    Series,
    /// Instances picked in a selection tab (plan-67), possibly from several
    /// series; never a whole study.
    Selection,
    Study,
    Patient,
}

impl ScopeLevel {
    fn label(self) -> &'static str {
        match self {
            ScopeLevel::Instance => "instance",
            ScopeLevel::Series => "series",
            ScopeLevel::Selection => "selection",
            ScopeLevel::Study => "study",
            ScopeLevel::Patient => "patient",
        }
    }
}

/// Study-level attributes (plan-56 §4): changing one below study scope leaves
/// the study's other series disagreeing with it.
const STUDY_LEVEL_TAGS: &[Tag] = &[
    tags::STUDY_INSTANCE_UID,       // StudyInstanceUID
    tags::STUDY_DATE,               // StudyDate
    tags::STUDY_TIME,               // StudyTime
    tags::STUDY_DESCRIPTION,        // StudyDescription
    tags::ACCESSION_NUMBER,         // AccessionNumber
    tags::STUDY_ID,                 // StudyID
    tags::REFERRING_PHYSICIAN_NAME, // ReferringPhysicianName
];

/// What the tab asks the app to do this frame.
pub enum TabRequest {
    /// Start the job.
    Run(AnonymizeRequest),
    /// Run the engine on one instance and report what it would change.
    Preview(PreviewRequest),
    /// List objects outside the scope that reference instances in it.
    CheckReferences(RefCheckRequest),
    /// Open a new tab on a wider scope, carrying these settings.
    Widen(WidenRequest),
    /// Run the defacing header pass (plan-57 §4.2).
    HeaderScan(HeaderScanRequest),
    /// Open an MPR viewer to author defacing geometry for this tab (§6).
    DefineInViewer(DefineRequest),
    /// Bring the viewer that authored a frame's geometry to the front.
    ShowViewer(TabId),
    /// Preview a Strict run's report instance (plan-64) in a PDF tab.
    ViewReport(Box<ReportInstanceView>),
}

/// A report instance a Strict run wrote, for the PDF preview: the object, and
/// a file holding it for *View DICOM attributes*.
#[derive(Clone)]
pub struct ReportInstanceView {
    pub path: PathBuf,
    pub obj: dicom_object::DefaultDicomObject,
}

/// Classify every retrieved instance for the defacing coverage table.
pub struct HeaderScanRequest {
    pub items: Vec<crate::app::deface_coverage::ScanItem>,
    pub tx: Sender<crate::app::deface_coverage::HeaderScan>,
    /// Keeps the retrieved copies alive while the pass reads them.
    pub temp_guard: Arc<TempDirGuard>,
}

/// A preview of the job on one retrieved instance (plan-56 §5).
pub struct PreviewRequest {
    pub config: DeidConfig,
    pub deface: Option<DefaceJob>,
    pub item: AnonymizeItem,
    pub earliest_study_date: Option<String>,
    pub patient_id: String,
    pub tx: Sender<PreviewResult>,
    /// Keeps the retrieved copy alive while the preview reads it.
    pub temp_guard: Arc<TempDirGuard>,
}

pub type PreviewResult = Result<PreviewOutcome, String>;

pub struct PreviewOutcome {
    /// One line per changed attribute, with values.
    pub lines: Vec<String>,
    /// What the engine would not guess at.
    pub notes: Vec<String>,
}

/// Which instances outside the scope reference instances in it (plan-56 §4).
pub struct RefCheckRequest {
    /// Every SOP Instance UID in the scope.
    pub sops: Vec<String>,
    pub tx: Sender<RefCheckResult>,
}

/// `(referring SOP Instance UID, modality, via which sequence)`.
pub type RefCheckResult = Result<Vec<(String, String, String)>, String>;

/// Open the tool again on a wider scope with these settings.
pub struct WidenRequest {
    pub to: ScopeLevel,
    pub patient_id: String,
    /// The study to widen to (`to == Study`).
    pub study_uid: Option<String>,
    pub config: DeidConfig,
}

enum PreviewState {
    Idle,
    Running(Receiver<PreviewResult>),
    Done(PreviewResult),
}

enum RefCheckState {
    Idle,
    Running(Receiver<RefCheckResult>),
    Done(RefCheckResult),
}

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
    /// The defacing job (plan-57), resolved from the coverage table.
    pub deface: Option<DefaceJob>,
    pub destination: Destination,
    pub items: Vec<AnonymizeItem>,
    /// Earliest StudyDate in the scope — `DateMode::ShiftToAnchor` resolves
    /// against it, and only the tab knows the whole scope.
    pub earliest_study_date: Option<String>,
    /// Original patient id, which seeds `DateMode::ShiftRandom`.
    pub patient_id: String,
    /// Preset or saved-profile name the settings came from, for the report.
    pub profile_label: String,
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
    InstanceDone {
        changed: usize,
    },
    InstanceError {
        series_uid: String,
        sop_uid: String,
        error: NotWritten,
    },
    /// The whole job finished; the report is what the job did, aggregated.
    Done {
        report: Box<RunReport>,
        /// A Strict run's first report instance, which the tab opens.
        report_instance: Option<Box<ReportInstanceView>>,
    },
    Error(String),
}

enum RunStatus {
    Idle,
    Running {
        done: usize,
        total: usize,
    },
    Done {
        written: usize,
        failed: usize,
        destination: String,
    },
    Error(String),
}

/// One instance the run did not write.
struct FailedInstance {
    series_uid: String,
    sop_uid: String,
    error: NotWritten,
}

/// The instances of one series the run did not write, as the tab shows them
/// once the run is done: the report in the output does not name them, so this
/// is where the operator learns which they are and can still fix it.
struct NotIncludedSeries {
    series_uid: String,
    /// Modality and description, from the scope tree.
    label: String,
    /// `(reason, what to do about it, count)`, most frequent first — the
    /// report's wording.
    reasons: Vec<(String, Option<&'static str>, usize)>,
    /// `(original SOP Instance UID, full error)`.
    instances: Vec<(String, String)>,
}

/// What the operator can do about an instance the run did not write.
fn fix_hint(error: &NotWritten) -> Option<&'static str> {
    use crate::dicomhelper::deident::{DefaceFailureKind, RefusalKind};
    let deface = "Deface this frame of reference in the Defacing section.";
    match error {
        NotWritten::Refused(r) => match r.kind {
            RefusalKind::BurnedIn => Some(
                "Check the images for burned-in text. Leave the series out, or correct \
                 Burned In Annotation (0028,0301) in the source if it is wrong.",
            ),
            RefusalKind::FaceUnconfirmed => Some(
                "Open the series in a viewer and, in its defacing options, confirm that \
                 it shows no face — or deface it.",
            ),
            RefusalKind::FaceNotDefaced => Some(deface),
            RefusalKind::PseudonymConflict => {
                Some("Choose a Patient ID that does not contain the original one.")
            }
            RefusalKind::NoDefacingJob => {
                Some("Add the Defacing section and cover every frame of reference.")
            }
            RefusalKind::EncapsulatedDocument | RefusalKind::TooDeep => None,
        },
        NotWritten::Defacing(d) => match d.kind {
            DefaceFailureKind::NotCovered => Some(deface),
            DefaceFailureKind::Other => None,
        },
        NotWritten::Unreadable(_) | NotWritten::Unwritable(_) => {
            Some("See the log for the error; then run again.")
        }
    }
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
    /// The hierarchy level the tab was opened on (plan-56 §4).
    level: ScopeLevel,
    /// The connection keeps a reference index (folder sources), so references
    /// from outside the scope can be listed.
    references_available: bool,
    preview: PreviewState,
    ref_check: RefCheckState,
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
    /// Lookup dialog that inserts a tag into the rule text, at the selection
    /// last seen in the editor (char indices, sorted).
    rules_lookup: AttributeLookupDialog,
    rules_selection: (usize, usize),

    /// Saved configurations, loaded once when the tab opens. Two tabs open at
    /// the same time each hold their own copy and a save writes the whole file,
    /// so the last save wins — the same trade `ExtractPresets` makes, for a list
    /// that is short and edited by hand.
    profiles: DeidProfiles,
    /// Name of the saved profile the settings came from, cleared as soon as any
    /// setting is edited: the config is then no longer that profile.
    active_profile: Option<String>,
    /// The "Save as…" row — open, the name being typed, and whether the UID
    /// seed travels with the profile.
    save_open: bool,
    save_name: String,
    save_seed: bool,
    /// The export row, shown when the settings carry a UID seed: whether the
    /// seed goes into the file is the operator's choice, as for saving.
    export_open: bool,
    export_seed: bool,
    /// Outcome of the last save or delete, shown under the row.
    profile_status: Option<String>,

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
    /// The finished job's report, kept so it can be saved. Cleared when the
    /// next run starts.
    run_report: Option<Box<RunReport>>,
    /// Outcome of the last report save, shown beside the button.
    report_status: Option<String>,
    /// The finished Strict run's report instance, for *View report*.
    report_instance: Option<Box<ReportInstanceView>>,
    /// Open [`Self::report_instance`] this frame: once when the run is done,
    /// and on *View report*.
    view_report: bool,
    /// Instances that failed, as the run reports them.
    errors: Vec<FailedInstance>,
    /// [`Self::errors`] grouped by series, once the run is done.
    not_included: Vec<NotIncludedSeries>,

    /// Shared handle to the temp folder; removed once both this and the worker
    /// have released it.
    temp_guard: Arc<TempDirGuard>,
    /// Set on drop so the background fetch stops early.
    cancel: Arc<AtomicBool>,

    /// The Defacing section (plan-57), once added.
    deface: Option<deface::DefaceSection>,
    /// Viewer tabs open right now, so *Show in viewer* can tell a closed one.
    open_tabs: HashSet<TabId>,
}

impl AnonymizeTab {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        context_label: String,
        tree: ScopeTree,
        source: SourceKind,
        level: ScopeLevel,
        references_available: bool,
        archive_root: Option<PathBuf>,
        temp_guard: Arc<TempDirGuard>,
        cancel: Arc<AtomicBool>,
        rx: Receiver<ScopeFetchMsg>,
    ) -> Self {
        // A bulk *modification* is the common case; de-identification is one
        // click away (plan-56 decision 1).
        let config = DeidConfig::preset(Preset::Modify);
        Self {
            context_label,
            tree,
            source,
            level,
            references_available,
            preview: PreviewState::Idle,
            ref_check: RefCheckState::Idle,
            archive_root,
            folder_refused: None,
            rules_text: String::new(),
            rule_errors: Vec::new(),
            rules_lookup: AttributeLookupDialog::picker(egui::Id::unique((
                "anon_rules_lookup",
                Arc::as_ptr(&cancel) as usize,
            ))),
            rules_selection: (0, 0),
            config,
            profiles: DeidProfiles::load_or_default(),
            active_profile: None,
            save_open: false,
            save_name: String::new(),
            save_seed: true,
            export_open: false,
            export_seed: false,
            profile_status: None,
            destination: None,
            replace_confirmed: false,
            confirm_open: false,
            rx: Some(rx),
            run_rx: None,
            status: RunStatus::Idle,
            notes: Vec::new(),
            attrs_changed: 0,
            run_report: None,
            report_instance: None,
            view_report: false,
            report_status: None,
            errors: Vec::new(),
            not_included: Vec::new(),
            temp_guard,
            cancel,
            deface: None,
            open_tabs: HashSet::new(),
        }
    }

    /// Which viewer tabs are open this frame (plan-57 §6).
    pub fn set_open_tabs(&mut self, ids: HashSet<TabId>) {
        self.open_tabs = ids;
    }

    /// A viewer sent defacing geometry for this tab (*Use for anonymization*).
    pub fn receive_deface_spec(&mut self, spec: DefaceSpec, viewer: TabId) {
        self.deface
            .get_or_insert_with(deface::DefaceSection::new)
            .receive(spec, viewer);
    }

    /// A viewer's *Confirm: no face* (Strict): the operator looked at frame
    /// `for_uid` there and found no face to remove.
    pub fn confirm_no_face(&mut self, for_uid: String, viewer: TabId) {
        if let Some(section) = self.deface.as_mut() {
            section.confirm_no_face(for_uid, viewer);
        }
    }

    /// Opened from a viewer with *Anonymize study with defacing…*: start in
    /// de-identify mode with that viewer's geometry.
    pub fn seed_deface(&mut self, spec: DefaceSpec, viewer: TabId) {
        if self.mode() != JobMode::Deidentify {
            let mut config = DeidConfig::preset(Preset::offered(JobMode::Deidentify)[0]);
            config.changes = std::mem::take(&mut self.config.changes);
            config.rules = std::mem::take(&mut self.config.rules);
            self.apply_config(config, None);
        }
        self.receive_deface_spec(spec, viewer);
    }

    /// The failed instances by series, in scope-tree order, each labelled as
    /// the tree shows it.
    fn group_not_included(&self) -> Vec<NotIncludedSeries> {
        use crate::dicomhelper::deident::report::failure_reason;
        let mut labels: Vec<(String, String)> = Vec::new();
        self.tree.for_each_selected(|inst| {
            if labels.last().is_none_or(|(uid, _)| uid != inst.series_uid) {
                let label = match (inst.modality, inst.series_description) {
                    (m, "") => format!("{m} series"),
                    (m, d) => format!("{m} — {d}"),
                };
                labels.push((inst.series_uid.to_owned(), label));
            }
        });
        let mut groups: Vec<NotIncludedSeries> = Vec::new();
        for failed in &self.errors {
            let idx = match groups
                .iter()
                .position(|g| g.series_uid == failed.series_uid)
            {
                Some(idx) => idx,
                None => {
                    let label = labels
                        .iter()
                        .find(|(uid, _)| *uid == failed.series_uid)
                        .map(|(_, label)| label.clone())
                        .unwrap_or_else(|| "Series".to_owned());
                    groups.push(NotIncludedSeries {
                        series_uid: failed.series_uid.clone(),
                        label,
                        reasons: Vec::new(),
                        instances: Vec::new(),
                    });
                    groups.len() - 1
                }
            };
            let group = &mut groups[idx];
            // One reason text is one kind of failure, so its first instance
            // decides the hint.
            let reason = failure_reason(&failed.error);
            match group.reasons.iter_mut().find(|(r, _, _)| *r == reason) {
                Some((_, _, count)) => *count += 1,
                None => group.reasons.push((reason, fix_hint(&failed.error), 1)),
            }
            group
                .instances
                .push((failed.sop_uid.clone(), failed.error.to_string()));
        }
        let order = |uid: &str| labels.iter().position(|(u, _)| u == uid);
        groups.sort_by_key(|g| order(&g.series_uid));
        for group in &mut groups {
            group.reasons.sort_by_key(|r| std::cmp::Reverse(r.2));
        }
        groups
    }

    /// What the run left out, by series, with what to do about it — and a way
    /// to leave those series out of the next run.
    fn show_not_included(&mut self, ui: &mut Ui) {
        if self.not_included.is_empty() {
            return;
        }
        let total: usize = self.not_included.iter().map(|g| g.instances.len()).sum();
        let mut deselect: Vec<String> = Vec::new();
        egui::Frame::group(ui.style())
            .stroke(egui::Stroke::new(1.0, WARN_COLOR))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(format!(
                        "⚠ {total} instance(s) in {} series were not included in the output",
                        self.not_included.len()
                    ))
                    .color(WARN_COLOR)
                    .strong(),
                );
                ui.label(
                    RichText::new(
                        "The report in the output states only why and how many, never \
                         which. Fix the cause and run again, or deselect the series to \
                         leave them out knowingly.",
                    )
                    .weak(),
                );
                for group in &self.not_included {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} — {} instance(s)",
                                group.label,
                                group.instances.len()
                            ))
                            .strong(),
                        );
                        if ui
                            .small_button("Deselect series")
                            .on_hover_text("Untick this series in the scope for the next run")
                            .clicked()
                        {
                            deselect.push(group.series_uid.clone());
                        }
                    });
                    for (reason, hint, count) in &group.reasons {
                        ui.label(format!("• {reason} ({count})"));
                        if let Some(hint) = hint {
                            ui.indent(("anon_fix_hint", &group.series_uid, reason), |ui| {
                                ui.label(RichText::new(format!("→ {hint}")).weak());
                            });
                        }
                    }
                    egui::CollapsingHeader::new("Instances")
                        .id_salt(("anon_not_included", &group.series_uid))
                        .show(ui, |ui| {
                            for (sop_uid, error) in &group.instances {
                                ui.label(
                                    RichText::new(format!("{sop_uid}: {error}"))
                                        .small()
                                        .color(Color32::RED),
                                );
                            }
                        });
                }
            });
        for uid in deselect {
            self.tree.set_series_checked(&uid, false);
            self.not_included.retain(|g| g.series_uid != uid);
        }
    }

    /// Defacing applies to this run: added, and de-identifying.
    fn deface_active(&self) -> bool {
        self.deface.is_some() && self.mode() == JobMode::Deidentify
    }

    /// The defacing job the next run carries.
    fn deface_job(&self) -> Option<DefaceJob> {
        if !self.deface_active() {
            return None;
        }
        self.deface.as_ref().and_then(|d| d.job(&self.tree))
    }

    /// Hand the tab the channel the worker reports on.
    pub fn set_run_channel(&mut self, rx: Receiver<AnonMsg>, total: usize) {
        self.run_rx = Some(rx);
        self.status = RunStatus::Running { done: 0, total };
        self.notes.clear();
        self.errors.clear();
        self.not_included.clear();
        self.attrs_changed = 0;
        self.run_report = None;
        self.report_status = None;
        self.report_instance = None;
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
                    Ok(AnonMsg::InstanceError {
                        series_uid,
                        sop_uid,
                        error,
                    }) => {
                        self.errors.push(FailedInstance {
                            series_uid,
                            sop_uid,
                            error,
                        });
                    }
                    Ok(AnonMsg::Done {
                        report,
                        report_instance,
                    }) => {
                        // Show the report as soon as the run is done.
                        self.view_report = report_instance.is_some();
                        self.report_instance = report_instance;
                        self.not_included = self.group_not_included();
                        self.notes = report
                            .note_rows()
                            .into_iter()
                            .map(|(text, count)| format!("({count}×) {text}"))
                            .collect();
                        self.status = RunStatus::Done {
                            written: report.instances_written,
                            failed: report.instances_failed,
                            destination: report.destination.clone(),
                        };
                        self.run_report = Some(report);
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

        if let PreviewState::Running(rx) = &self.preview {
            match rx.try_recv() {
                Ok(result) => self.preview = PreviewState::Done(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint(),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.preview = PreviewState::Done(Err("the preview stopped".to_owned()))
                }
            }
        }
        if let RefCheckState::Running(rx) = &self.ref_check {
            match rx.try_recv() {
                Ok(result) => self.ref_check = RefCheckState::Done(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint(),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ref_check = RefCheckState::Done(Err("the check stopped".to_owned()))
                }
            }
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
                "{} change(s) or rule line(s) do not parse.",
                self.rule_errors.len()
            ));
        }
        if self.mode() == JobMode::Modify && !self.modifies_anything() {
            return Some(
                "Nothing to change yet: set an identity, UID, date or private-attribute \
                 option, or add a change."
                    .to_owned(),
            );
        }
        let Some(dest) = &self.destination else {
            return Some(
                "Choose an output destination — none is pre-selected, because one of \
                 them replaces the source data."
                    .to_owned(),
            );
        };
        if self.config.is_strict() {
            if dest.is_replace() {
                return Some(
                    "Strict writes copies only: choose a folder or a zip archive.".to_owned(),
                );
            }
            if let Some(problem) = self.strict_patient_id_problem() {
                return Some(problem);
            }
        }
        if dest.is_replace() && !self.full_scope_selected() {
            return Some(
                "Replacing the originals covers the whole scope; clear the pruned \
                 selection or choose another destination."
                    .to_owned(),
            );
        }
        if self.deface_active() {
            if matches!(self.config.uids, UidMode::Retain) {
                return Some(
                    "Defacing cannot be combined with Retain UIDs: changed pixels and \
                     contours need new UIDs."
                        .to_owned(),
                );
            }
            if let Some(reason) = self
                .deface
                .as_ref()
                .and_then(|d| d.blocked_reason(&self.tree))
            {
                return Some(reason);
            }
        }
        None
    }

    /// What is wrong with the Strict replacement Patient ID, if anything. The
    /// engine checks every object as well; this catches it before the run.
    fn strict_patient_id_problem(&self) -> Option<String> {
        let id = match &self.config.patient_id {
            ReplaceMode::Fixed(id) => id.trim(),
            ReplaceMode::Remove | ReplaceMode::Keep => "",
        };
        if id.is_empty() {
            return Some("Strict needs a replacement Patient ID.".to_owned());
        }
        if crate::dicomhelper::deident::strict::pseudonym_conflict(id, self.tree.patient_id()) {
            return Some(
                "The replacement Patient ID must not contain the original Patient ID.".to_owned(),
            );
        }
        None
    }

    /// Whether a Modify run would change anything at all. A run that changes
    /// nothing would still rewrite every file (and, replacing, fill the
    /// recycle bin), so it is not offered.
    fn modifies_anything(&self) -> bool {
        let c = &self.config;
        !matches!(c.patient_name, ReplaceMode::Keep)
            || !matches!(c.patient_id, ReplaceMode::Keep)
            || c.other_ids
            || c.birth_date != BirthDateMode::Keep
            || matches!(c.uids, UidMode::Remap { .. })
            || !matches!(c.dates, DateMode::Keep)
            || c.private != PrivateMode::Retain
            || !c.changes.is_empty()
            || c.rules.iter().any(|l| {
                let l = l.split('#').next().unwrap_or("").trim();
                !l.is_empty()
            })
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
            deface: self.deface_job(),
            destination: self
                .destination
                .clone()
                .expect("run button is gated on a destination"),
            items: self.collect_items(),
            earliest_study_date: self.earliest_study_date(),
            patient_id: self.tree.patient_id().to_owned(),
            profile_label: match &self.active_profile {
                Some(name) => name.clone(),
                None => self.config.preset.label().to_owned(),
            },
            temp_guard: Arc::clone(&self.temp_guard),
        }
    }

    // ── Rendering ─────────────────────────────────────────────────────────

    /// Take over the settings of the tab this one was widened from.
    pub fn adopt_config(&mut self, config: DeidConfig) {
        self.apply_config(config, None);
    }

    fn mode(&self) -> JobMode {
        self.config.mode
    }

    /// Returns what the app should do for the tab this frame.
    pub fn show_inline(&mut self, ui: &mut Ui) -> Option<TabRequest> {
        self.poll(ui.ctx());
        let mut request = None;

        ui.horizontal(|ui| {
            ui.strong("Modify / Anonymize");
            ui.weak(&self.context_label);
        });
        ui.add_space(2.0);

        self.show_fetch_status(ui);
        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("anonymize_body")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.show_mode_row(ui);
                ui.add_space(4.0);
                self.show_settings(ui);
                if let Some(r) = self.show_scope_warnings(ui) {
                    request = Some(r);
                }
                if self.mode() == JobMode::Deidentify {
                    ui.separator();
                    if let Some(r) = self.show_deface(ui) {
                        request = Some(r);
                    }
                }
                ui.separator();
                if let Some(r) = self.show_preview(ui) {
                    request = Some(r);
                }
                ui.separator();
                self.show_destination(ui);
                ui.separator();
                if let Some(r) = self.show_run_row(ui) {
                    request = Some(TabRequest::Run(r));
                }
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

        if std::mem::take(&mut self.view_report)
            && let Some(view) = &self.report_instance
        {
            request = Some(TabRequest::ViewReport(view.clone()));
        }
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
                RichText::new(format!("All {total} instances available locally.")).color(OK_COLOR),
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

    // ── Mode ──────────────────────────────────────────────────────────────

    /// Modify or de-identify. Switching applies the mode's default preset and
    /// keeps the change table and the rule text (plan-56 §3).
    fn show_mode_row(&mut self, ui: &mut Ui) {
        let mut switch_to = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Mode").strong());
            for mode in [JobMode::Modify, JobMode::Deidentify] {
                if ui
                    .radio(self.mode() == mode, mode.label())
                    .on_hover_text(match mode {
                        JobMode::Modify => {
                            "Change what you configure here and nothing else. No \
                             confidentiality profile, nothing stamped into the data."
                        }
                        JobMode::Deidentify => {
                            "PS3.15 Annex E de-identification: the Basic Profile with \
                             the options you choose, stamped into every object."
                        }
                    })
                    .clicked()
                    && self.mode() != mode
                {
                    switch_to = Some(mode);
                }
            }
        });
        if let Some(mode) = switch_to {
            let preset = Preset::offered(mode)[0];
            let mut config = DeidConfig::preset(preset);
            config.changes = std::mem::take(&mut self.config.changes);
            config.rules = std::mem::take(&mut self.config.rules);
            self.apply_config(config, None);
            self.preview = PreviewState::Idle;
        }
    }

    // ── Settings ──────────────────────────────────────────────────────────

    /// Preset / saved-profile picker plus the save and delete controls.
    ///
    /// One combo lists both, because both answer the same question: a preset is
    /// a starting point compiled into the binary, a saved profile is a whole
    /// configuration the operator kept. Picking either replaces the settings.
    fn show_profile_row(&mut self, ui: &mut Ui) {
        // Deferred so the combo closure does not mutate what it is drawing.
        let mut load_preset = None;
        let mut load_profile = None;

        ui.horizontal(|ui| {
            ui.label(RichText::new("Profile").strong());
            let selected_text = match &self.active_profile {
                Some(name) => name.clone(),
                None => self.config.preset.label().to_owned(),
            };
            egui::ComboBox::from_id_salt("anon_profile")
                .selected_text(selected_text)
                .width(280.0)
                .show_ui(ui, |ui| {
                    ui.weak("Presets");
                    for &preset in Preset::offered(self.config.mode) {
                        let selected =
                            self.active_profile.is_none() && self.config.preset == preset;
                        if ui
                            .selectable_label(selected, preset.label())
                            .on_hover_text(preset.description())
                            .clicked()
                        {
                            load_preset = Some(preset);
                        }
                    }
                    if self.active_profile.is_none() && self.config.preset == Preset::Custom {
                        ui.weak(Preset::Custom.label());
                    }
                    if !self.profiles.profiles.is_empty() {
                        ui.separator();
                        ui.weak("Saved profiles");
                        for profile in &self.profiles.profiles {
                            let selected =
                                self.active_profile.as_deref() == Some(profile.name.as_str());
                            let label = match (profile.has_seed(), profile.config.mode) {
                                (true, JobMode::Modify) => format!("{} 🔑 (modify)", profile.name),
                                (false, JobMode::Modify) => format!("{} (modify)", profile.name),
                                (true, JobMode::Deidentify) => format!("{} 🔑", profile.name),
                                (false, JobMode::Deidentify) => profile.name.clone(),
                            };
                            let hover = if profile.has_seed() {
                                "Carries a UID seed: runs from this profile map the same \
                                 original UIDs to the same new ones."
                            } else {
                                "No UID seed: every run draws a fresh random one."
                            };
                            if ui
                                .selectable_label(selected, label)
                                .on_hover_text(hover)
                                .clicked()
                            {
                                load_profile = Some(profile.name.clone());
                            }
                        }
                    }
                });

            if ui.button("Save as…").clicked() {
                self.save_open = !self.save_open;
                self.save_name = self.active_profile.clone().unwrap_or_default();
                self.save_seed = self.config.seed().is_some();
                self.profile_status = None;
            }
            let deletable = self.active_profile.clone();
            if ui
                .add_enabled(deletable.is_some(), egui::Button::new("Delete"))
                .on_disabled_hover_text("Select a saved profile to delete it")
                .clicked()
                && let Some(name) = deletable
            {
                self.profiles.remove(&name);
                self.profile_status = Some(match self.profiles.save() {
                    Ok(()) => format!("Deleted profile {name}."),
                    Err(e) => format!("Could not save the profile list: {e}"),
                });
                self.active_profile = None;
            }
            ui.separator();
            if ui
                .button("Import…")
                .on_hover_text("Load a profile file exported from this tool, and keep it.")
                .clicked()
            {
                self.import_profile();
            }
            if ui
                .button("Export…")
                .on_hover_text(
                    "Write the current settings — mode, options, change table and \
                     rules — to a file another installation can import.",
                )
                .clicked()
            {
                if self.config.seed().is_some() {
                    // The seed is linkage material: ask before it leaves.
                    self.export_open = !self.export_open;
                    self.export_seed = false;
                } else {
                    self.export_profile(false);
                }
            }

            if self.config.preset == Preset::Pseudonymize && self.active_profile.is_none() {
                ui.label(RichText::new("⚠ not a PS3.15 profile").color(WARN_COLOR))
                    .on_hover_text(Preset::Pseudonymize.description());
            }
        });

        if let Some(preset) = load_preset {
            self.apply_config(DeidConfig::preset(preset), None);
        }
        if let Some(name) = load_profile
            && let Some(profile) = self.profiles.get(&name)
        {
            let config = profile.config.clone();
            self.apply_config(config, Some(name));
        }

        if self.save_open {
            self.show_save_row(ui);
        }
        if self.export_open {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.export_seed, "Include the UID seed")
                    .on_hover_text(
                        "With the seed, runs from the imported profile map the same \
                         original UIDs to the same new ones. Anyone holding the file and \
                         the source data can recompute the mapping.",
                    );
                if ui.button("Export…").clicked() {
                    let include = self.export_seed;
                    self.export_open = false;
                    self.export_profile(include);
                }
                if ui.button("Cancel").clicked() {
                    self.export_open = false;
                }
            });
        }
        if let Some(status) = &self.profile_status {
            ui.label(RichText::new(status).weak());
        }
    }

    /// Replace the whole settings surface, keeping the rules editor in step
    /// with the config it now shows.
    fn apply_config(&mut self, config: DeidConfig, profile: Option<String>) {
        // A saved or imported profile that claims Strict gets the lock back.
        let config = config.enforce_strict();
        self.rules_text = config.rules.join("\n");
        self.rules_selection = (0, 0);
        self.config = config;
        self.reparse_rules();
        self.active_profile = profile;
        self.profile_status = None;
    }

    /// Parse the change table and the rule text together, as the engine will.
    fn reparse_rules(&mut self) {
        let (_, errors) = parse_job_rules(&self.config);
        self.rule_errors = errors;
    }

    /// Write the current settings to a profile file.
    fn export_profile(&mut self, include_seed: bool) {
        let name = self
            .active_profile
            .clone()
            .unwrap_or_else(|| self.config.preset.label().to_owned());
        let profile = crate::dicomhelper::deident::DeidProfile {
            name: name.clone(),
            config: self.config.clone(),
        };
        let text = match profile.to_export_json(include_seed) {
            Ok(text) => text,
            Err(e) => {
                self.profile_status = Some(format!("Could not export: {e}"));
                return;
            }
        };
        let file_name: String = name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let Some(path) = rfd::FileDialog::new()
            .set_title("Export profile")
            .set_file_name(format!("{file_name}.json"))
            .add_filter("Profile", &["json"])
            .save_file()
        else {
            return;
        };
        self.profile_status = Some(match std::fs::write(&path, text) {
            Ok(()) if include_seed => {
                format!("Exported {name} with its UID seed to {}.", path.display())
            }
            Ok(()) => format!("Exported {name} to {}.", path.display()),
            Err(e) => format!("Could not write {}: {e}", path.display()),
        });
    }

    /// Read a profile file, keep it among the saved profiles and load it. A
    /// name already taken by a different profile gets a suffix rather than
    /// overwriting it.
    fn import_profile(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Import profile")
            .add_filter("Profile", &["json"])
            .pick_file()
        else {
            return;
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                self.profile_status = Some(format!("Could not read {}: {e}", path.display()));
                return;
            }
        };
        let fallback = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Imported".to_owned());
        let mut profile =
            match crate::dicomhelper::deident::DeidProfile::from_export_json(&text, &fallback) {
                Ok(profile) => profile,
                Err(e) => {
                    self.profile_status = Some(format!("Could not import: {e}"));
                    return;
                }
            };
        if profile.name.trim().is_empty() {
            profile.name = fallback;
        }
        let mut name = profile.name.trim().to_owned();
        if self
            .profiles
            .get(&name)
            .is_some_and(|existing| existing.config != profile.config)
        {
            let mut n = 1;
            name = loop {
                let candidate = if n == 1 {
                    format!("{name} (imported)")
                } else {
                    format!("{name} (imported {n})")
                };
                if self.profiles.get(&candidate).is_none() {
                    break candidate;
                }
                n += 1;
            };
        }
        self.profiles.insert(name.clone(), profile.config.clone());
        let saved = self.profiles.save();
        self.apply_config(profile.config, Some(name.clone()));
        self.profile_status = Some(match saved {
            Ok(()) => format!(
                "Imported profile {name} ({}).",
                profile_mode_label(&self.config)
            ),
            Err(e) => format!("Imported {name}, but the profile list could not be saved: {e}"),
        });
    }

    fn show_save_row(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label("Name:");
            ui.add(
                egui::TextEdit::singleline(&mut self.save_name)
                    .desired_width(200.0)
                    .hint_text("Trial ABC intake"),
            );
            let has_seed = self.config.seed().is_some();
            if has_seed {
                ui.checkbox(&mut self.save_seed, "Save the UID seed")
                    .on_hover_text(
                        "With the seed, later runs from this profile map the same \
                         original UIDs to the same new ones, which is what links a \
                         follow-up study to this one. It is also linkage material at \
                         rest: anyone holding this file and the source archive can \
                         recompute the mapping.",
                    );
            }
            let name = self.save_name.trim().to_owned();
            if ui
                .add_enabled(!name.is_empty(), egui::Button::new("Save"))
                .on_disabled_hover_text("Give the profile a name")
                .clicked()
            {
                let mut config = self.config.clone();
                if has_seed && !self.save_seed {
                    config.clear_seed();
                }
                let replaced = self.profiles.get(&name).is_some();
                self.profiles.insert(name.clone(), config);
                self.profile_status = Some(match self.profiles.save() {
                    Ok(()) if replaced => format!("Replaced profile {name}."),
                    Ok(()) => format!("Saved profile {name}."),
                    Err(e) => format!("Could not save: {e}"),
                });
                self.active_profile = Some(name);
                self.save_open = false;
            }
            if ui.button("Cancel").clicked() {
                self.save_open = false;
            }
        });
    }

    fn show_settings(&mut self, ui: &mut Ui) {
        self.show_profile_row(ui);
        if self.config.is_strict() {
            self.show_strict_settings(ui);
            return;
        }

        ui.add_space(4.0);
        let deidentify = self.mode() == JobMode::Deidentify;
        egui::Grid::new("anon_settings")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                self.row_identity(ui);
                self.row_patient(ui);
                self.row_uids(ui);
                self.row_dates(ui);
                self.row_private(ui);
                // Device / institution identity and descriptor cleaning are
                // options of the PS3.15 profile, which Modify does not apply.
                if deidentify {
                    self.row_other(ui);
                }
            });

        let deviations = self.config.profile_deviations();
        if deidentify && !deviations.is_empty() {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "⚠ These settings do not implement a PS3.15 profile ({}). The \
                     objects will carry no DeidentificationMethodCodeSequence and will \
                     be stamped PatientIdentityRemoved = NO.",
                    deviations.join("; ").to_lowercase()
                ))
                .color(WARN_COLOR),
            )
            .on_hover_text(
                "Every other retain switch maps onto a PS3.15 option code, so a run \
                 using those still implements the Basic Profile with options and says \
                 so. Retaining all private attributes or the real birth date does not, \
                 and stamping a profile the data does not meet would be a false claim.",
            );
        }

        ui.add_space(6.0);
        self.show_change_table(ui);
        ui.add_space(4.0);
        self.show_rules(ui);
    }

    /// The Strict preset: the Patient ID is the one setting that can change,
    /// and editing it keeps the preset. Everything else is listed, not offered.
    fn show_strict_settings(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Patient ID:");
            let mut id = match &self.config.patient_id {
                ReplaceMode::Fixed(id) => id.clone(),
                ReplaceMode::Remove | ReplaceMode::Keep => String::new(),
            };
            let edited = ui
                .add(
                    egui::TextEdit::singleline(&mut id)
                        .id_salt("anon_strict_pid")
                        .desired_width(160.0)
                        .hint_text("SUBJ-001"),
                )
                .on_hover_text(
                    "The pseudonym written as Patient ID. It must not contain the \
                     original Patient ID.",
                )
                .changed();
            let fresh = ui
                .button("New random")
                .on_hover_text("Draw a new ANON-xxxxxxxx pseudonym.")
                .clicked();
            if edited || fresh {
                self.config.patient_id = ReplaceMode::Fixed(if fresh {
                    crate::dicomhelper::deident::config::random_pseudonym()
                } else {
                    id
                });
                // Still Strict, but no longer the saved profile it came from.
                self.active_profile = None;
                self.profile_status = None;
            }
        });
        if let Some(problem) = self.strict_patient_id_problem() {
            ui.label(RichText::new(problem).color(Color32::RED));
        }
        ui.add_space(4.0);
        ui.label(RichText::new("Locked settings").strong());
        for line in [
            "Patient Name ANONYMOUS; Accession Number, Study ID and other IDs removed",
            "No PS3.15 retain option: birth date, sex, age, size, weight and other \
             characteristics removed",
            "UIDs replaced from a random seed that is never saved",
            "Dates removed, as the PS3.15 Basic Profile says",
            "Private attributes, device and institution identity removed",
            "Names and free text the PS3.15 table does not list removed",
            "Not written: objects that may carry burned-in text, and head or neck \
             images that were not defaced",
            "Output to a folder or zip only; no change table, no rules",
        ] {
            ui.label(RichText::new(format!("• {line}")).small());
        }
    }

    /// Any edit below moves the config off its preset — and off the saved
    /// profile it came from, which it no longer is.
    fn touched(&mut self) {
        self.config.preset = Preset::Custom;
        self.active_profile = None;
        self.profile_status = None;
    }

    fn row_identity(&mut self, ui: &mut Ui) {
        ui.label("Identity");
        let offer_keep = self.mode() == JobMode::Modify;
        ui.vertical(|ui| {
            let mut name = self.config.patient_name.clone();
            if replace_mode_row(
                ui,
                "Patient Name",
                "anon_pn",
                &mut name,
                "ANONYMOUS",
                offer_keep,
            ) {
                self.config.patient_name = name;
                self.touched();
            }
            let mut id = self.config.patient_id.clone();
            if replace_mode_row(ui, "Patient ID", "anon_pid", &mut id, "ANON001", offer_keep) {
                self.config.patient_id = id;
                self.touched();
            }
            let mut other = self.config.other_ids;
            let label = if offer_keep {
                "Empty Accession Number / Study ID / other patient IDs"
            } else {
                "Replace Accession Number / Study ID / other IDs"
            };
            if ui.checkbox(&mut other, label).changed() {
                self.config.other_ids = other;
                self.touched();
            }
        });
        ui.end_row();
    }

    fn row_patient(&mut self, ui: &mut Ui) {
        ui.label("Patient");
        let deidentify = self.mode() == JobMode::Deidentify;
        ui.vertical(|ui| {
            let mut retain = self.config.retain_patient_characteristics;
            // A profile option: Modify applies no profile, so nothing to retain.
            if deidentify
                && ui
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
                changed |= ui
                    .radio_value(&mut mode, BirthDateMode::Keep, "Keep")
                    .changed();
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
            // *Remove* means "as the profile says", which Modify does not apply.
            let deidentify = self.config.mode == JobMode::Deidentify;
            ui.horizontal(|ui| {
                if deidentify {
                    changed |= ui
                        .radio_value(&mut mode, DateMode::Remove, "Remove")
                        .changed();
                }
                changed |= ui
                    .radio_value(&mut mode, DateMode::Keep, "Keep (full dates)")
                    .changed();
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
            if mode == PrivateMode::Retain && self.config.mode == JobMode::Deidentify {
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

    /// The change table (plan-56 §1.3): one row per change, compiled to the
    /// rule language. Runs before the rule text.
    fn show_change_table(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Changes").strong());
        ui.label(
            RichText::new(
                "Applied after the settings above, before the rule text. Where: \
                 sequence steps like (3006,0020)-> — empty for the top level; every \
                 item of a sequence unless written :n.",
            )
            .weak()
            .small(),
        );

        let row_errors: Vec<(usize, String)> = self
            .rule_errors
            .iter()
            .filter(|e| e.origin == rules::RuleOrigin::Table)
            .map(|e| (e.line, e.message.clone()))
            .collect();
        let mut changed = false;
        let mut remove: Option<usize> = None;
        egui::Grid::new("anon_change_table")
            .num_columns(7)
            .spacing([6.0, 4.0])
            .striped(true)
            .show(ui, |ui| {
                for header in ["Where", "Attribute", "", "VR", "Action", "Value", ""] {
                    ui.label(RichText::new(header).small().strong());
                }
                ui.end_row();
                for (idx, row) in self.config.changes.iter_mut().enumerate() {
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut row.path)
                                .id_salt(("chg_path", idx))
                                .desired_width(150.0)
                                .hint_text("(top level)")
                                .code_editor(),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut row.tag)
                                .id_salt(("chg_tag", idx))
                                .desired_width(150.0)
                                .hint_text("PatientName or (0010,0010)"),
                        )
                        .changed();
                    // What the attribute field resolved to, so a typo shows.
                    match crate::dicomhelper::dicom_edit::parse_tag(&row.tag) {
                        Ok(tag) => {
                            let keyword = crate::dicomhelper::dicom_edit::dictionary_keyword(tag)
                                .unwrap_or("private / unknown");
                            ui.label(
                                RichText::new(format!(
                                    "({:04X},{:04X}) {keyword}",
                                    tag.group(),
                                    tag.element()
                                ))
                                .small()
                                .weak(),
                            );
                        }
                        Err(_) => {
                            ui.label("");
                        }
                    }
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut row.vr)
                                .id_salt(("chg_vr", idx))
                                .desired_width(32.0)
                                .hint_text("auto"),
                        )
                        .on_hover_text(
                            "Leave empty to use the attribute's own VR, or the \
                             dictionary's. Needed for private tags (e.g. LO).",
                        )
                        .changed();
                    egui::ComboBox::from_id_salt(("chg_action", idx))
                        .selected_text(row.action.label())
                        .width(130.0)
                        .show_ui(ui, |ui| {
                            for action in ChangeAction::ALL {
                                changed |= ui
                                    .selectable_value(&mut row.action, action, action.label())
                                    .changed();
                            }
                        });
                    ui.add_enabled_ui(row.action.takes_value(), |ui| {
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut row.value)
                                    .id_salt(("chg_value", idx))
                                    .desired_width(180.0),
                            )
                            .changed();
                    });
                    if ui
                        .small_button("✕")
                        .on_hover_text("Remove this change")
                        .clicked()
                    {
                        remove = Some(idx);
                    }
                    ui.end_row();
                    if let Some((_, msg)) = row_errors.iter().find(|(line, _)| *line == idx + 1) {
                        ui.label("");
                        ui.label(
                            RichText::new(format!("⚠ {msg}"))
                                .color(Color32::RED)
                                .small(),
                        );
                        ui.end_row();
                    }
                }
            });
        if let Some(idx) = remove {
            self.config.changes.remove(idx);
            changed = true;
        }
        if ui.button("+ Add change").clicked() {
            self.config.changes.push(ChangeRow::default());
            changed = true;
        }
        if changed {
            self.reparse_rules();
            self.touched();
        }
    }

    fn show_rules(&mut self, ui: &mut Ui) {
        let editor_id = ui.make_persistent_id("anon_rules_text");
        ui.collapsing("Advanced: rule text", |ui| {
            ui.label(
                RichText::new(
                    "One rule per line, applied after the change table, so a rule always \
                     wins. `path=value` set, `path?=value` replace if present, \
                     `path+=value` add if absent, `-path` delete. A path is \
                     `(gggg,eeee)->(gggg,eeee)`, with `:n` after a sequence step for item \
                     n (otherwise every item) and `[VR]` after the last tag when the VR \
                     is not known.",
                )
                .weak(),
            );
            if ui
                .button("🔍 Insert attribute…")
                .on_hover_text(
                    "Search the DICOM dictionary by name and insert the tag at the cursor",
                )
                .clicked()
            {
                self.rules_lookup.open();
            }
            let output = egui::TextEdit::multiline(&mut self.rules_text)
                .id(editor_id)
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .code_editor()
                .hint_text("(0008,1030)=Study description")
                .show(ui);
            if let Some(range) = output.cursor_range {
                let [a, b] = range.sorted_cursors();
                self.rules_selection = (a.index.0, b.index.0);
            }
            if output.response.changed() {
                self.rules_changed();
            }
            for err in self
                .rule_errors
                .iter()
                .filter(|e| e.origin == rules::RuleOrigin::Text)
            {
                ui.label(RichText::new(format!("⚠ {err}")).color(Color32::RED));
            }
        });
        if let Some(tag) = self.rules_lookup.show(ui.ctx()) {
            self.insert_rule_tag(ui.ctx(), editor_id, &tag);
        }
    }

    fn rules_changed(&mut self) {
        self.config.rules = self.rules_text.lines().map(|l| l.to_owned()).collect();
        self.reparse_rules();
        self.touched();
    }

    /// Replace the editor's last selection with `tag` and put the cursor
    /// after it, so a following pick extends a sequence path.
    fn insert_rule_tag(&mut self, ctx: &egui::Context, editor_id: egui::Id, tag: &str) {
        let text = &self.rules_text;
        let byte_at = |ci: usize| text.char_indices().nth(ci).map_or(text.len(), |(b, _)| b);
        let (start, end) = self.rules_selection;
        let (start_b, end_b) = (byte_at(start), byte_at(end));
        self.rules_text.replace_range(start_b..end_b, tag);
        let cursor = start + tag.chars().count();
        self.rules_selection = (cursor, cursor);
        let mut state = egui::text_edit::TextEditState::load(ctx, editor_id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(cursor),
            )));
        state.store(ctx, editor_id);
        ctx.memory_mut(|m| m.request_focus(editor_id));
        self.rules_changed();
    }

    // ── Scope warnings (plan-56 §4) ───────────────────────────────────────

    /// Tags the job writes at the top level of every object: identity
    /// settings, other IDs, date shifts, and root-level table rows and rules.
    fn root_tags_written(&self) -> HashSet<Tag> {
        let mut out = HashSet::new();
        let (rules, _) = parse_job_rules(&self.config);
        for rule in rules.iter().filter(|r| r.path.steps.is_empty()) {
            out.insert(rule.path.leaf);
        }
        if !matches!(self.config.patient_name, ReplaceMode::Keep) {
            out.insert(tags::PATIENT_NAME);
        }
        if !matches!(self.config.patient_id, ReplaceMode::Keep) {
            out.insert(tags::PATIENT_ID);
        }
        if self.config.birth_date != BirthDateMode::Keep {
            out.insert(tags::PATIENT_BIRTH_DATE);
        }
        if self.config.other_ids {
            out.insert(tags::ACCESSION_NUMBER);
            out.insert(tags::STUDY_ID);
        }
        if !matches!(self.config.dates, DateMode::Keep) {
            out.insert(tags::STUDY_DATE);
        }
        out
    }

    fn show_scope_warnings(&mut self, ui: &mut Ui) -> Option<TabRequest> {
        if self.level == ScopeLevel::Patient {
            return None;
        }
        let written = self.root_tags_written();
        let patient_level = written.iter().any(|t| t.group() == 0x0010);
        let study_level = written.iter().any(|t| STUDY_LEVEL_TAGS.contains(t));
        let remaps_uids = matches!(self.config.uids, UidMode::Remap { .. });
        if !(patient_level || (study_level && self.level < ScopeLevel::Study) || remaps_uids) {
            return None;
        }

        let mut request = None;
        ui.add_space(4.0);
        let scope = self.level.label();
        if patient_level {
            ui.label(
                RichText::new(format!(
                    "⚠ Patient attributes change, but only in this {scope}: the patient's \
                     other studies keep their old values."
                ))
                .color(WARN_COLOR),
            );
        }
        if study_level && self.level < ScopeLevel::Study {
            ui.label(
                RichText::new(format!(
                    "⚠ Study attributes change, but only in this {scope}: the study's other \
                     series keep their old values."
                ))
                .color(WARN_COLOR),
            );
        }
        if remaps_uids {
            ui.label(
                RichText::new(format!(
                    "⚠ UIDs are replaced in this {scope} only: objects outside it that \
                     reference these instances keep pointing at the old UIDs."
                ))
                .color(WARN_COLOR),
            );
            if self.references_available {
                ui.horizontal(|ui| {
                    let running = matches!(self.ref_check, RefCheckState::Running(_));
                    if ui
                        .add_enabled(
                            !running && self.tree.retrieve_done(),
                            egui::Button::new("Check references from outside the scope"),
                        )
                        .clicked()
                    {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let mut sops = Vec::new();
                        self.tree
                            .for_each_selected(|s| sops.push(s.sop_uid.to_owned()));
                        self.ref_check = RefCheckState::Running(rx);
                        request = Some(TabRequest::CheckReferences(RefCheckRequest { sops, tx }));
                    }
                    if running {
                        ui.spinner();
                    }
                });
                match &self.ref_check {
                    RefCheckState::Done(Ok(refs)) if refs.is_empty() => {
                        ui.label(
                            RichText::new("No object outside the scope references it.")
                                .color(OK_COLOR),
                        );
                    }
                    RefCheckState::Done(Ok(refs)) => {
                        ui.label(
                            RichText::new(format!(
                                "{} object(s) outside the scope reference it — widen the \
                                 scope to the patient to rewrite them with the same UIDs:",
                                refs.len()
                            ))
                            .color(WARN_COLOR),
                        );
                        for (sop, modality, via) in refs.iter().take(12) {
                            ui.label(RichText::new(format!("  {modality} {sop} — {via}")).small());
                        }
                        if refs.len() > 12 {
                            ui.weak(format!("  … and {} more", refs.len() - 12));
                        }
                    }
                    RefCheckState::Done(Err(e)) => {
                        ui.label(
                            RichText::new(format!("Reference check failed: {e}"))
                                .color(Color32::RED),
                        );
                    }
                    _ => {}
                }
            }
        }

        ui.horizontal(|ui| {
            if ui
                .button("Widen scope to the patient")
                .on_hover_text("Open this tool on the whole patient with these settings.")
                .clicked()
            {
                request = Some(self.widen(ScopeLevel::Patient));
            }
            if self.level < ScopeLevel::Study
                && study_level
                && ui
                    .button("Widen scope to the study")
                    .on_hover_text("Open this tool on the whole study with these settings.")
                    .clicked()
            {
                request = Some(self.widen(ScopeLevel::Study));
            }
        });
        request
    }

    fn widen(&self, to: ScopeLevel) -> TabRequest {
        let mut study_uid = None;
        self.tree.for_each_selected(|s| {
            if study_uid.is_none() {
                study_uid = Some(s.study_uid.to_owned());
            }
        });
        TabRequest::Widen(WidenRequest {
            to,
            patient_id: self.tree.patient_id().to_owned(),
            study_uid,
            config: self.config.clone(),
        })
    }

    // ── Defacing (plan-57) ────────────────────────────────────────────────

    fn show_deface(&mut self, ui: &mut Ui) -> Option<TabRequest> {
        // Strict always defaces: the section is there and cannot be removed.
        let strict = self.config.is_strict();
        if strict && self.deface.is_none() {
            self.deface = Some(deface::DefaceSection::new());
        }
        if let Some(section) = self.deface.as_mut() {
            section.set_strict(strict);
        }
        let Some(section) = self.deface.as_mut() else {
            if ui
                .button("Add defacing…")
                .on_hover_text(
                    "Remove the face from every image of the job with a cut plane and \
                     a dental block positioned in an MPR viewer, and cut the RTSTRUCT \
                     contours and SEG masks the same way.",
                )
                .clicked()
            {
                self.deface = Some(deface::DefaceSection::new());
            }
            return None;
        };
        let replace = self.destination.as_ref().is_some_and(|d| d.is_replace());
        let retain = matches!(self.config.uids, UidMode::Retain);
        let (request, remove) = section.show(
            ui,
            &mut self.tree,
            &self.temp_guard,
            replace,
            retain,
            &self.open_tabs,
        );
        if remove {
            self.deface = None;
        }
        request
    }

    // ── Preview (plan-56 §5) ──────────────────────────────────────────────

    fn show_preview(&mut self, ui: &mut Ui) -> Option<TabRequest> {
        let mut request = None;
        ui.horizontal(|ui| {
            let running = matches!(self.preview, PreviewState::Running(_));
            let mut first = None;
            self.tree.for_each_selected(|s| {
                if first.is_none() {
                    first = Some(AnonymizeItem {
                        study_uid: s.study_uid.to_owned(),
                        series_uid: s.series_uid.to_owned(),
                        modality: s.modality.to_owned(),
                        sop_uid: s.sop_uid.to_owned(),
                        path: s.path.to_owned(),
                    });
                }
            });
            let enabled = !running && first.is_some() && self.rule_errors.is_empty();
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new("👁 Preview first selected instance"),
                )
                .on_hover_text(
                    "Run the settings on one retrieved instance and list what would \
                     change, with values. Writes nothing.",
                )
                .on_disabled_hover_text(
                    "Needs a retrieved instance in the selection and rules that parse.",
                )
                .clicked()
                && let Some(item) = first
            {
                let (tx, rx) = std::sync::mpsc::channel();
                self.preview = PreviewState::Running(rx);
                request = Some(TabRequest::Preview(PreviewRequest {
                    config: self.config.clone(),
                    deface: self.deface_job(),
                    item,
                    earliest_study_date: self.earliest_study_date(),
                    patient_id: self.tree.patient_id().to_owned(),
                    tx,
                    temp_guard: Arc::clone(&self.temp_guard),
                }));
            }
            if running {
                ui.spinner();
            }
        });
        match &self.preview {
            PreviewState::Done(Ok(outcome)) => {
                egui::CollapsingHeader::new(format!("Preview: {} change(s)", outcome.lines.len()))
                    .id_salt("anon_preview")
                    .default_open(true)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("anon_preview_scroll")
                            .max_height(220.0)
                            .show(ui, |ui| {
                                if outcome.lines.is_empty() {
                                    ui.weak("Nothing would change.");
                                }
                                for line in &outcome.lines {
                                    ui.label(RichText::new(line).monospace().small());
                                }
                                for note in &outcome.notes {
                                    ui.label(RichText::new(format!("note: {note}")).weak().small());
                                }
                            });
                    });
            }
            PreviewState::Done(Err(e)) => {
                ui.label(RichText::new(format!("Preview failed: {e}")).color(Color32::RED));
            }
            _ => {}
        }
        request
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

        // Strict writes copies: a refused object must leave its original in
        // place, never a gap where it was.
        if self.source == SourceKind::Folder && !self.config.is_strict() {
            let selected = self.destination.as_ref().is_some_and(|d| d.is_replace());
            if ui
                .radio(selected, "Replace the originals in this folder")
                .on_hover_text(
                    "Replaces the files this job reads; the originals go to the recycle \
                     bin. It needs the whole scope and an explicit confirmation.",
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
            "that is the folder this job reads from — writing changed copies beside \
             the originals leaves the same instances in the tree twice. Use \
             \"Replace the originals\" or pick a different folder."
                .to_owned()
        })
    }

    // ── Run ───────────────────────────────────────────────────────────────

    fn show_run_row(&mut self, ui: &mut Ui) -> Option<AnonymizeRequest> {
        let mut request = None;
        let blocked = self.blocked_reason();
        let (checked, ready) = self.tree.selection_counts();

        let run_label = match self.mode() {
            JobMode::Modify => "✏ Modify",
            JobMode::Deidentify => "🕶 Anonymize",
        };
        ui.horizontal(|ui| {
            let resp = ui.add_enabled(
                blocked.is_none(),
                egui::Button::new(RichText::new(run_label).strong()),
            );
            let resp = match &blocked {
                Some(reason) => resp.on_disabled_hover_text(reason),
                None => resp,
            };
            if resp.clicked() {
                let replace_pending = self
                    .destination
                    .as_ref()
                    .is_some_and(|d| d.is_replace() && !self.replace_confirmed);
                // Objects written unmasked are repeated in a confirmation
                // before every run (plan-57 §4.4).
                let unmasked_pending = !self.unmasked_listing().is_empty();
                if replace_pending || unmasked_pending {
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
                if self.destination.as_ref().is_some_and(|d| d.is_replace()) {
                    self.replace_confirmed = true;
                }
                request = Some(self.build_request());
            }
        }
        request
    }

    /// The *write unmasked* rows of an active defacing job.
    fn unmasked_listing(&self) -> Vec<String> {
        if !self.deface_active() {
            return Vec::new();
        }
        self.deface
            .as_ref()
            .map(|d| d.unmasked_summary(&self.tree))
            .unwrap_or_default()
    }

    /// The replace confirmation. Returns `Some(true)` on confirm, `Some(false)`
    /// on cancel, `None` while it is still open.
    fn show_confirm(&mut self, ui: &mut Ui) -> Option<bool> {
        let (checked, _) = self.tree.selection_counts();
        let mut answer = None;
        let replace = self.destination.as_ref().is_some_and(|d| d.is_replace());
        let unmasked = self.unmasked_listing();
        let defacing = self.deface_active();
        let title = if replace {
            "Replace the originals?"
        } else {
            "Write objects unmasked?"
        };
        egui::Window::new(title)
            .id(egui::Id::unique("anon_confirm"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ui.ctx(), |ui| {
                let what = match self.config.mode {
                    JobMode::Modify => "modified",
                    JobMode::Deidentify => "de-identified",
                };
                if !unmasked.is_empty() {
                    ui.label(
                        RichText::new(
                            "These objects may show the face and will be written \
                             unmasked, without a defacing claim:",
                        )
                        .color(WARN_COLOR)
                        .strong(),
                    );
                    for line in &unmasked {
                        ui.label(RichText::new(format!("  • {line}")).color(WARN_COLOR));
                    }
                    ui.add_space(6.0);
                }
                if !replace {
                    ui.horizontal(|ui| {
                        if ui
                            .button(RichText::new("Run anyway").color(WARN_COLOR))
                            .clicked()
                        {
                            answer = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            answer = Some(false);
                        }
                    });
                    return;
                }
                if defacing {
                    ui.label(
                        RichText::new(
                            "Pixel data and contours will be overwritten; the originals \
                             go to the recycle bin.",
                        )
                        .color(WARN_COLOR),
                    );
                }
                ui.label(
                    RichText::new(format!(
                        "{checked} file(s) in this folder connection will be replaced \
                         with their {what} versions."
                    ))
                    .strong(),
                );
                ui.label(
                    RichText::new(
                        "The originals are moved to the recycle bin, from where they can \
                         be restored. Files whose SOP Instance UID changes are renamed \
                         after the new UID.",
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

    /// Offer the finished job's report for saving.
    ///
    /// It records tags, actions and counts and lists the written instances by
    /// their output identity — never a removed value — so it is evidence of
    /// what was done rather than a copy of what was removed.
    fn show_report_row(&mut self, ui: &mut Ui) {
        let Some(report) = &self.run_report else {
            return;
        };
        let mut save_to = None;
        let (file_name, hover) = match report.mode {
            JobMode::Modify => (
                "modification-report.md",
                "What the job did: per attribute, the action taken, how many instances \
                 it affected, and examples of the values before and after.",
            ),
            JobMode::Deidentify => (
                "deidentification-report.md",
                "What the job did: per attribute, the action taken and how many \
                 instances it affected, plus the PS3.15 option codes the written \
                 objects claim. Records no attribute values.",
            ),
        };
        ui.horizontal(|ui| {
            if ui
                .button("💾 Save run report…")
                .on_hover_text(hover)
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_file_name(file_name)
                    .add_filter("Markdown", &["md"])
                    .add_filter("Text", &["txt"])
                    .save_file()
            {
                save_to = Some(path);
            }
            ui.weak(format!(
                "{} attribute(s) over {} row(s)",
                report.total_changes(),
                report.rows().len()
            ));
        });
        // A Strict run saved its PDF on its own; say where, or why not.
        match &report.saved_pdf {
            Some(Ok(path)) => {
                ui.label(RichText::new(format!("Report saved as PDF: {path}")).color(OK_COLOR));
            }
            Some(Err(e)) => {
                ui.label(
                    RichText::new(format!(
                        "⚠ The PDF report could not be saved ({e}). Save it with the \
                         button above."
                    ))
                    .color(Color32::RED),
                );
            }
            None => {}
        }
        // And as an Encapsulated PDF instance in each study (plan-64).
        match &report.saved_dicom {
            Some(Ok(where_)) => {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Report stored as DICOM {where_}")).color(OK_COLOR),
                    );
                    if self.report_instance.is_some()
                        && ui
                            .button("📄 View report")
                            .on_hover_text("Preview the report instance in a PDF tab")
                            .clicked()
                    {
                        self.view_report = true;
                    }
                });
            }
            Some(Err(e)) => {
                ui.label(
                    RichText::new(format!(
                        "⚠ The report could not be stored as DICOM in {e}. The PDF \
                         file above still holds it."
                    ))
                    .color(Color32::RED),
                );
            }
            None => {}
        }
        if let Some(path) = save_to {
            let text = report.to_markdown();
            self.report_status = Some(match std::fs::write(&path, text) {
                Ok(()) => format!("Report written to {}", path.display()),
                Err(e) => format!("Could not write the report: {e}"),
            });
        }
        if let Some(status) = &self.report_status {
            ui.label(RichText::new(status).weak());
        }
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
                let verb = match self.config.mode {
                    JobMode::Modify => "Modifying",
                    JobMode::Deidentify => "De-identifying",
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("{verb}: {done} / {total}"))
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
                        "✔ {written} instance(s) written to {destination} — \
                         {changed} attribute(s) changed"
                    )
                } else {
                    format!(
                        "{written} instance(s) written to {destination} \
                         ({changed} attribute(s) changed); {failed} not included — \
                         see below"
                    )
                };
                let color = if *failed == 0 { OK_COLOR } else { WARN_COLOR };
                ui.label(RichText::new(text).color(color));
                self.show_report_row(ui);
            }
            RunStatus::Error(e) => {
                ui.label(RichText::new(format!("The run failed: {e}")).color(Color32::RED));
            }
        }
        if !self.notes.is_empty() {
            ui.collapsing(
                format!("{} note(s) from the engine", self.notes.len()),
                |ui| {
                    for note in &self.notes {
                        ui.label(RichText::new(note).weak());
                    }
                },
            );
        }
        self.show_not_included(ui);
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

fn profile_mode_label(config: &DeidConfig) -> &'static str {
    match config.mode {
        JobMode::Modify => "modify",
        JobMode::Deidentify => "de-identify",
    }
}

fn to_anchor(text: &str) -> DateMode {
    let mut anchor = [b'0'; 8];
    for (slot, byte) in anchor.iter_mut().zip(text.bytes()) {
        *slot = byte;
    }
    DateMode::ShiftToAnchor { anchor }
}

/// One `Keep` / `Remove` / `Fixed(…)` row; `Keep` only when `offer_keep`
/// (Modify mode). Returns true when the value changed.
fn replace_mode_row(
    ui: &mut Ui,
    label: &str,
    id_salt: &str,
    mode: &mut ReplaceMode,
    hint: &str,
    offer_keep: bool,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(format!("{label}:"));
        let is_keep = matches!(mode, ReplaceMode::Keep);
        if offer_keep && ui.radio(is_keep, "Keep").clicked() && !is_keep {
            *mode = ReplaceMode::Keep;
            changed = true;
        }
        let is_remove = matches!(mode, ReplaceMode::Remove);
        if ui.radio(is_remove, "Remove").clicked() && !is_remove {
            *mode = ReplaceMode::Remove;
            changed = true;
        }
        let is_fixed = matches!(mode, ReplaceMode::Fixed(_));
        let mut text = match mode {
            ReplaceMode::Fixed(v) => v.clone(),
            ReplaceMode::Remove | ReplaceMode::Keep => String::new(),
        };
        if ui.radio(is_fixed, "Replace with").clicked() && !is_fixed {
            *mode = ReplaceMode::Fixed(if offer_keep {
                String::new()
            } else {
                hint.to_owned()
            });
            changed = true;
        }
        if matches!(mode, ReplaceMode::Fixed(_))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The hint each failure kind gets, pinned before the failures became
    /// typed (plan-77 phase 7 step 3). `None` where the run gives none.
    #[test]
    fn every_failure_kind_gets_the_hint_it_had() {
        let burned = "Check the images for burned-in text";
        let confirm = "Open the series in a viewer";
        let deface = "Deface this frame of reference";
        let pseudonym = "Choose a Patient ID";
        let section = "Add the Defacing section";
        let log = "See the log";
        let expected: [Option<&str>; 16] = [
            Some(burned),    // Burned In Annotation is YES
            Some(burned),    // US without Burned In Annotation
            Some(burned),    // secondary capture without it
            Some(pseudonym), // replacement Patient ID
            None,            // encapsulated document
            Some(section),   // no defacing job
            Some(deface),    // may show the face, not defaced
            Some(deface),    // (twice)
            Some(confirm),   // no Body Part Examined, unconfirmed
            None,            // nested too deep
            Some(deface),    // frame of reference not covered
            Some(deface),    // ROI: not covered
            None,            // enhanced multi-frame
            None,            // cannot be masked
            Some(log),       // unreadable
            Some(log),       // unwritable
        ];
        let fixture = crate::dicomhelper::deident::report::failure_fixture();
        assert_eq!(fixture.len(), expected.len());
        for ((_, error, _), want) in fixture.iter().zip(expected) {
            let reason = crate::dicomhelper::deident::report::failure_reason(error);
            let got = fix_hint(error);
            match want {
                Some(prefix) => assert!(
                    got.is_some_and(|h| h.starts_with(prefix)),
                    "{reason}: {got:?}"
                ),
                None => assert_eq!(got, None, "{reason}"),
            }
        }
    }
}
