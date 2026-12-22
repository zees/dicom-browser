use std::collections::{HashMap, HashSet};

use crate::backend::references::InstanceReferences;
use crate::backend::{LoadState, Patient};
use egui::{Color32, RichText, Sense, Ui};

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TreeSelection {
    pub patient_idx: Option<usize>,
    pub study_idx: Option<usize>,
    pub series_idx: Option<usize>,
    pub instance_idx: Option<usize>,
}

impl TreeSelection {
    pub fn level(&self) -> SelectionLevel {
        if self.instance_idx.is_some() {
            SelectionLevel::Instance
        } else if self.series_idx.is_some() {
            SelectionLevel::Series
        } else if self.study_idx.is_some() {
            SelectionLevel::Study
        } else if self.patient_idx.is_some() {
            SelectionLevel::Patient
        } else {
            SelectionLevel::None
        }
    }
}

/// One instance of the main tree, by UID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceKey {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
}

/// Instances picked with Ctrl/Shift-click in the main tree (plan-67 §7).
///
/// Lives next to [`TreeSelection`], which stays the focused node for every
/// other consumer. Keyed by UID, never by position, and confined to one
/// patient: a pick in another patient starts a new set. The set is only a
/// way to open the selection tab with these instances checked.
#[derive(Debug, Clone, Default)]
pub struct MultiSelection {
    /// SOP Instance UID → (Study UID, Series UID).
    picks: HashMap<String, (String, String)>,
    /// The last instance clicked without Shift: where a Shift range starts.
    anchor: Option<InstanceKey>,
}

/// An instance's `(si, ri, ii)` position within its patient.
pub type InstancePos = (usize, usize, usize);

/// Which modifiers an instance click carried.
#[derive(Debug, Clone, Copy, Default)]
pub struct PickModifiers {
    /// Ctrl (Cmd on macOS): toggle one instance, or add a range to the set.
    pub toggle: bool,
    /// Shift: a range from the anchor, within the anchor's series.
    pub range: bool,
}

impl MultiSelection {
    pub fn clear(&mut self) {
        self.picks.clear();
        self.anchor = None;
    }

    pub fn len(&self) -> usize {
        self.picks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.picks.is_empty()
    }

    pub fn contains(&self, sop_uid: &str) -> bool {
        self.picks.contains_key(sop_uid)
    }

    /// Apply a click on instance `ii` of series `ri` in study `si` of
    /// `patient`. A plain click drops the set and only moves the anchor.
    pub fn click(
        &mut self,
        patient: &Patient,
        si: usize,
        ri: usize,
        ii: usize,
        mods: PickModifiers,
    ) {
        let Some(study) = patient.studies.get(si) else {
            return;
        };
        let Some(series) = study.series.get(ri) else {
            return;
        };
        let Some(instance) = series.instances.get(ii) else {
            return;
        };
        let key = InstanceKey {
            study_uid: study.study_instance_uid.clone(),
            series_uid: series.series_instance_uid.clone(),
            sop_uid: instance.sop_instance_uid.clone(),
        };
        let in_patient = |study_uid: &str| {
            patient
                .studies
                .iter()
                .any(|s| s.study_instance_uid == study_uid)
        };
        if self
            .picks
            .values()
            .next()
            .is_some_and(|(study_uid, _)| !in_patient(study_uid))
        {
            self.picks.clear();
        }
        if self
            .anchor
            .as_ref()
            .is_some_and(|a| !in_patient(&a.study_uid))
        {
            self.anchor = None;
        }

        // Shift: from the anchor to here, if the anchor is in this series.
        let anchor_ii = self
            .anchor
            .as_ref()
            .filter(|a| a.study_uid == key.study_uid && a.series_uid == key.series_uid)
            .and_then(|a| {
                series
                    .instances
                    .iter()
                    .position(|inst| inst.sop_instance_uid == a.sop_uid)
            });
        if mods.range
            && let Some(from) = anchor_ii
        {
            if !mods.toggle {
                self.picks.clear();
            }
            for inst in &series.instances[from.min(ii)..=from.max(ii)] {
                self.insert(&key.study_uid, &key.series_uid, &inst.sop_instance_uid);
            }
            return;
        }

        if mods.toggle {
            // The first Ctrl-click keeps the instance clicked before it, as
            // in a file manager: click A, Ctrl-click B → both.
            if self.picks.is_empty()
                && let Some(a) = self.anchor.take()
                && a.sop_uid != key.sop_uid
            {
                self.insert(&a.study_uid, &a.series_uid, &a.sop_uid);
            }
            if self.picks.remove(&key.sop_uid).is_none() {
                self.insert(&key.study_uid, &key.series_uid, &key.sop_uid);
            }
        } else if mods.range {
            // Shift without a usable anchor picks just this one.
            self.picks.clear();
            self.insert(&key.study_uid, &key.series_uid, &key.sop_uid);
        } else {
            self.picks.clear();
        }
        self.anchor = Some(key);
    }

    fn insert(&mut self, study_uid: &str, series_uid: &str, sop_uid: &str) {
        self.picks.insert(
            sop_uid.to_owned(),
            (study_uid.to_owned(), series_uid.to_owned()),
        );
    }

    /// The picks as positions in `patients`, in tree order, with the patient
    /// they are in. Picks the tree no longer has are left out; `None` when
    /// none is left.
    pub fn resolve(&self, patients: &[Patient]) -> Option<(usize, Vec<InstancePos>)> {
        for (pi, patient) in patients.iter().enumerate() {
            let mut found = Vec::new();
            for (si, study) in patient.studies.iter().enumerate() {
                for (ri, series) in study.series.iter().enumerate() {
                    for (ii, inst) in series.instances.iter().enumerate() {
                        if self.picks.get(&inst.sop_instance_uid).is_some_and(
                            |(study_uid, series_uid)| {
                                *study_uid == study.study_instance_uid
                                    && *series_uid == series.series_instance_uid
                            },
                        ) {
                            found.push((si, ri, ii));
                        }
                    }
                }
            }
            if !found.is_empty() {
                return Some((pi, found));
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectionLevel {
    None,
    Patient,
    Study,
    Series,
    Instance,
}

// ---------------------------------------------------------------------------
// Search marks (highlights tree nodes that contain a search hit)
// ---------------------------------------------------------------------------

const SEARCH_HIT_COLOR: Color32 = Color32::from_rgb(255, 180, 0);

/// Marker for a patient whose server-side data this tree does not show
/// (plan-41). The same amber as the tab-level badge in `browser_body.rs`, so
/// the two read as one idea at two scopes; the *glyph* differs from the search
/// hit's `●` because two near-identical orange dots on one row meaning
/// unrelated things is exactly what would confuse.
const CHANGED_COLOR: Color32 = Color32::from_rgb(0xE8, 0xA3, 0x3D);
const CHANGED_HINT: &str = "New data on the server — press ⟳ to reload.";
/// The patient-level variant: a patient *can* be brought up to date on its own
/// (plan-47 §4.7), which is the whole point of the mark being actionable.
const CHANGED_PATIENT_HINT: &str =
    "New data on the server — reload the patient to bring it up to date.";

/// Shown under an expanded study the archive answered with no series at all.
///
/// Without it the row is silently blank, which reads as "still loading" or as a
/// bug. It matters most for a tree painted from the stored snapshot, where the
/// row can be a study the archive no longer has (plan-46 §9.1) — but the
/// sentence is deliberately about *this* archive's answer rather than about the
/// cache, because a live query can return the same thing.
const EMPTY_STUDY_NOTE: &str = "(no series)";
const EMPTY_STUDY_HINT: &str = "The archive returned no series for this study. It may have been removed since this \
     list was read — press ⟳ to reload.";

/// The change-feed marks for one tab, borrowed for rendering.
///
/// Grouped rather than passed as three more arguments: `show_tree`'s list is
/// already at the `too_many_arguments` threshold, and these three are always
/// read together.
///
/// All three are keyed by **DICOM identity** — patient ID and Instance UIDs —
/// never by tree position, because they are written by a background poll that
/// knows nothing about the current tree and must survive it being re-sorted or
/// rebuilt. A study or series mark also marks its ancestors, so a collapsed
/// patient still shows that something below it moved.
pub struct ChangeMarks<'a> {
    pub patients: &'a HashSet<String>,
    pub studies: &'a HashSet<String>,
    pub series: &'a HashSet<String>,
    /// Patient IDs with a scoped reload in flight (plan-47 §4.7). Keyed by ID
    /// for the same reason the marks are, and drawn as the spinner the tree
    /// already uses at study and series level.
    pub reloading: &'a HashSet<String>,
}

/// What the Reload entries need in order to decide whether they can run
/// (plan-47 §4.7).
#[derive(Clone, Copy)]
pub struct ReloadState<'a> {
    /// A top-level query is rebuilding this tab; it owns the tree while it runs.
    pub loading_patients: bool,
    pub reloading: &'a HashSet<String>,
}

/// Why a scoped reload cannot run right now, or `None` when it can.
///
/// One place, so the menu entry's disabled hover text and the action handler's
/// own guard cannot drift apart.
pub fn reload_blocked(
    patient_id: &str,
    loading_patients: bool,
    reloading: &HashSet<String>,
) -> Option<&'static str> {
    if patient_id.trim().is_empty() {
        // The query key would be meaningless; `discover_new_patients` skips
        // exactly this case for the same reason (plan-47 §4.2).
        Some("This patient has no Patient ID, so the archive cannot be asked about it")
    } else if loading_patients {
        Some("A query is already reloading the whole tree")
    } else if reloading.contains(patient_id) {
        Some("This patient is already reloading")
    } else {
        None
    }
}

/// Draw one Reload entry, disabled with its reason when it cannot run.
/// Returns whether it was clicked.
fn reload_button(ui: &mut Ui, label: &str, hint: &str, blocked: Option<&'static str>) -> bool {
    let resp = ui.add_enabled(blocked.is_none(), egui::Button::new(label));
    if let Some(reason) = blocked {
        resp.on_disabled_hover_text(reason);
        return false;
    }
    let resp = resp.on_hover_text(hint);
    if resp.clicked() {
        ui.close();
        return true;
    }
    false
}

/// Which attribute made a node match (plan-67 §5.1): the first of the node's
/// own attributes that contains the search text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchReason {
    pub tag: String,
    pub name: String,
    pub value: String,
}

/// A node's address in `SearchMarks::reasons`: `(pi, si, ri, ii)` with the
/// levels below the node `None`.
pub type MarkKey = (usize, Option<usize>, Option<usize>, Option<usize>);

#[derive(Default, Clone)]
pub struct SearchMarks {
    pub active: bool,
    /// The text the marks were computed for (the field may have been edited
    /// since).
    pub needle: String,
    pub patients: HashSet<usize>,
    pub studies: HashSet<(usize, usize)>,
    pub series: HashSet<(usize, usize, usize)>,
    pub instances: HashSet<(usize, usize, usize, usize)>,
    /// Why each node whose *own* attributes matched did so. An ancestor that
    /// is marked only because of a descendant has no entry.
    pub reasons: HashMap<MarkKey, MatchReason>,
}

impl SearchMarks {
    pub fn clear(&mut self) {
        self.active = false;
        self.needle.clear();
        self.patients.clear();
        self.studies.clear();
        self.series.clear();
        self.instances.clear();
        self.reasons.clear();
    }
}

// ---------------------------------------------------------------------------
// Tree actions (signalled back to the caller for lazy loading)
// ---------------------------------------------------------------------------

/// What [`TreeAction::ViewRtDose`] opens: an RT bundle's doses with its plan
/// and structure set.
pub struct RtDoseView {
    pub pi: usize,
    /// Anchor RT Dose instance (bundle lookup + tab identity). This is
    /// the first dose of `initial_dose_sop_uids`, or the bundle's first
    /// dose when that list is empty.
    pub dose: crate::backend::InstanceRef,
    /// SOP UIDs of the doses to load initially (single dose, or an
    /// auto-summable set of disjoint PLAN tiles). Empty when the bundle's
    /// PLAN doses overlap — then nothing is loaded and the dose selection
    /// dialog opens for the user to decide.
    pub initial_dose_sop_uids: Vec<String>,
    /// Referenced RT Plan (from the same bundle), if present.
    pub plan: Option<crate::backend::InstanceRef>,
    /// Referenced RT Structure Set (from the same bundle), if present.
    pub rtstruct: Option<crate::backend::InstanceRef>,
    /// Where the archive keeps the RT Images the sweep listed. The tab
    /// resolves its plan's DRR references against it once the plan has
    /// loaded (plan-57 §7), for the MLC pane.
    pub rt_image_locations: std::sync::Arc<crate::model::RtImageLocations>,
}

pub enum TreeAction {
    /// User double-clicked an instance – open attribute viewer.
    InstanceActivated(usize, usize, usize, usize),
    /// User selected this instance as file A for a later diff.
    SelectDiffBase(usize, usize, usize, usize),
    /// User requested diff against the currently selected base instance.
    CompareWithDiffBase(usize, usize, usize, usize),
    /// User requested diff against one of the currently open attribute tabs.
    CompareWithOpenFile(usize, usize, usize, usize, String),
    /// Study node opened for the first time – caller should fetch series.
    LoadSeries(usize, usize),
    /// Series node opened for the first time – caller should fetch instances.
    LoadInstances(usize, usize, usize),
    /// User selected "View Series" from the series context menu.
    ViewSeries(usize, usize, usize),
    /// User selected "Trans-Move…" – open the Trans-Move dialog for this scope.
    /// Indices: (patient, study?, series?, instance?)
    OpenTransMove {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
    /// User selected "Search…" – open search panel in the sidebar.
    /// ii: Some(ii) for instance-level scope (already loaded, no C-FIND needed).
    OpenSearch {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
    /// Reference section of an instance was opened – caller should fetch from backend.
    LoadReferences(usize, usize, usize, usize),
    /// User double-clicked a reference node – navigate to that SOP instance UID.
    /// study_uid / series_uid may be empty when the context is unknown (e.g. incoming refs).
    NavigateToSop {
        sop_uid: String,
        study_uid: String,
        series_uid: String,
    },
    /// User selected "View Registration" on a Spatial Registration instance.
    ViewRegistration(usize, usize, usize, usize),
    /// User selected "View RT Structure Set" on an RTSTRUCT instance.
    ViewRtStructureSet(usize, usize, usize, usize),
    /// *Create Phantom from Structure Set…* on an RTSTRUCT instance
    /// (plan-90 §2.1).
    PhantomFromStructureSet(usize, usize, usize, usize),
    /// User selected "View Segmentation" on a SEG instance. Opens the whole
    /// SEG series (all instances) plus the resolved source images in MPR.
    ViewSegmentation(usize, usize, usize, usize),
    /// User selected "View" on a Key Object Selection (KO) instance. Resolves
    /// the KOS references and composites them (images + SEG + RTSTRUCT + RTDOSE)
    /// into a single MPR viewer tab.
    ViewKeyObjectSelection {
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    },
    /// User selected "View Dose" on an RTDOSE instance. Opens the dose grid as
    /// the primary volume of a new MPR tab (no CT background — for that, open
    /// the dose from its RT bundle).
    ViewDose {
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    },
    /// User selected "View MLC Leaves" on an RTPLAN instance.
    ViewMlcLeaves {
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    },
    /// User selected "View Dose References" on an RTPLAN instance.
    ViewDoseReferences {
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    },
    /// User clicked "View" on a bundle whose primary component is an RTSTRUCT.
    ViewRtStructureSetFromBundle {
        pi: usize,
        rtstruct: crate::backend::InstanceRef,
    },
    /// User clicked "View" on a bundle whose primary component is an RT Plan.
    ViewRtPlan {
        pi: usize,
        plan: crate::backend::InstanceRef,
        /// Referenced RT Structure Set (from the same bundle), if present.
        rtstruct: Option<crate::backend::InstanceRef>,
        /// Where the archive keeps the RT Images the sweep listed. The tab
        /// resolves its plan's DRR references against it once the plan has
        /// loaded (plan-57 §7), for the MLC pane.
        rt_image_locations: std::sync::Arc<crate::model::RtImageLocations>,
    },
    /// User clicked "View" on a bundle whose primary component is an RT Dose.
    ViewRtDose(RtDoseView),
    /// User clicked "View" on a dose-baseline bundle (plan-73): its KOS, and
    /// the bundle's doses looked up by its key, the primary dose.
    ViewBaselineBundle {
        pi: usize,
        kos: crate::backend::InstanceRef,
        /// The bundle's key: its primary dose's SOP Instance UID.
        primary_dose_sop_uid: String,
        /// The dose to show first — the primary one, or the one whose node in
        /// the bundle tree was viewed.
        initial_dose_sop_uid: String,
    },
    /// User selected "View DICOM attributes" on an instance – always opens the
    /// raw attribute tree, regardless of modality (e.g. for SR instances).
    ViewInstanceAttributes(usize, usize, usize, usize),
    /// *Preview PDF* on an Encapsulated PDF instance (plan-63).
    PreviewPdf(usize, usize, usize, usize),
    /// *Open in PDF viewer* on an Encapsulated PDF instance: no tab, the
    /// system viewer opens the document (plan-63 §6).
    OpenPdfExternally(usize, usize, usize, usize),
    /// User clicked "Open" on an RT Bundle item – open the raw AttributeEditor
    /// for that SOP instance, addressed by UIDs rather than tree indices
    /// (the instance may not be present in the in-memory patient tree).
    OpenInstanceAttributesByUid {
        pi: usize,
        instance: crate::backend::InstanceRef,
        /// Modality string used to label the new tab (e.g. "RTPLAN").
        modality: String,
    },
    /// User selected "Patient Overview" on a Patient node: open-or-focus that
    /// patient's combined Viewer tab and run *both* halves — every series in
    /// the patient, and the RT objects grouped into bundles.
    ///
    /// The two used to be separate entries (`Series Overview` / `View RT
    /// Data`), also offered at study level. Once plan-39 merged both panels
    /// into one always-both-visible tab, triggering only one half left the
    /// other empty for no reason the user could see, so there is now a single
    /// patient-level trigger.
    ViewPatientOverview { pi: usize },
    /// User chose "Create DicomLocator" – generate a shareable UID-based URI for this scope.
    CreateDicomLocator {
        pi: usize,
        si: usize,
        ri: Option<usize>,
        ii: Option<usize>,
    },
    /// User chose "Create FileLocator" – copy the actual file:// path of this instance.
    /// Only emitted when the active backend is a filesystem backend.
    CreateFileLocator {
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    },
    /// User chose "Show in Explorer" / "Reveal in Finder" / "Show in File
    /// Manager" – open this instance's containing folder with the file
    /// selected. Only emitted when the active backend is a filesystem backend;
    /// on any other backend `get_instance` would materialise a temp file and
    /// reveal *that*, which is not what the user asked to see.
    RevealInFileManager {
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    },
    /// User chose "Extract Data…" on a study node.
    ExtractDataStudy { pi: usize, si: usize },
    /// User chose "Extract Data…" on a series node.
    ExtractDataSeries { pi: usize, si: usize, ri: usize },
    /// User chose "Select instances…" on a patient, study or series: open the
    /// selection tab (plan-67 §4.5). `si`/`ri` are `None` for levels above
    /// the chosen scope.
    OpenSelection {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
    },
    /// User chose "Select instances (n)…" with instances picked by
    /// Ctrl/Shift-click: open the selection tab with exactly those checked
    /// (plan-67 §7). The picks are read from the browser tab.
    OpenMultiSelection,
    /// User chose "Select with references…" on an instance (filesystem
    /// backend only): open the selection tab on the instance plus the
    /// transitive closure of its outgoing references (plan-78).
    SelectWithReferences {
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    },
    /// User chose "Select (n) with references…": the same, seeded with the
    /// instances picked by Ctrl/Shift-click.
    SelectPickedWithReferences,
    /// User chose "Create Zip file…" on any hierarchy level.
    /// `si`/`ri`/`ii` are `None` for levels above the chosen scope.
    CreateZip {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
    /// User chose "Download…" on any hierarchy level: copy the scope's files
    /// into a folder the user picks (plan-42). `si`/`ri`/`ii` are `None` for
    /// levels above the chosen scope, exactly as for `CreateZip`.
    Download {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
    /// User chose "Anonymize…" on any hierarchy level. `si`/`ri`/`ii` are
    /// `None` for levels above the chosen scope, exactly as for `CreateZip`.
    Anonymize {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
    /// User chose "Delete" on any hierarchy level (filesystem backend only).
    /// `si`/`ri`/`ii` are `None` for levels above the chosen scope, selecting
    /// the whole Patient / Study / Series / Instance respectively.
    DeleteScope {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
    /// User chose "Delete tree" on an instance (filesystem backend only):
    /// delete the instance plus the transitive closure of its outgoing
    /// references.
    DeleteTree {
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    },
    /// User chose "Create Notification" on a Patient or Study node (FHIR
    /// backend only): create a FHIR Subscription scoped to that patient/study.
    /// `si` is `None` for patient scope, `Some(si)` for a single study.
    CreateNotification { pi: usize, si: Option<usize> },
    /// User chose "View ImagingStudy" on a Study node (FHIR backend only): open
    /// the FHIR ImagingStudy resource in a viewer tab.
    ViewImagingStudy { pi: usize, si: usize },
    /// User chose "Reload patient" — bring this patient's subtree up to
    /// date with one scoped query, merged into the tree in place (plan-47).
    ReloadPatient { pi: usize },
    /// User chose "Reload study" — the same machinery narrowed to one study.
    ReloadStudy { pi: usize, si: usize },
    /// A node was expanded, so whatever change mark it carried has been seen
    /// (plan-47 §4.3.1). Addressed by identity, because the marks are: a mark
    /// that cannot be dismissed stops being a signal.
    MarkSeen {
        patient_id: String,
        study_uid: Option<String>,
        series_uid: Option<String>,
    },
    /// A row started to be dragged (plan-81 §4): the caller builds the drag
    /// payload from this position in the same frame, while it is still valid.
    DragStarted {
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    },
}

// ---------------------------------------------------------------------------
// Tree state (open/closed nodes)
// ---------------------------------------------------------------------------

/// A pending request to scroll the selected tree row into view on the next
/// render. `Center` pins it mid-viewport (used for jumps like search matches or
/// navigation); `Visible` scrolls the minimal amount (used for arrow-key steps
/// so the view doesn't lurch on every keypress).
#[derive(Clone, Copy, Default, PartialEq)]
pub enum PendingScroll {
    #[default]
    None,
    Visible,
    Center,
}

impl PendingScroll {
    /// Alignment to pass to `scroll_to_me`: centered for `Center`, minimal
    /// (just-into-view) otherwise.
    fn align(self) -> Option<egui::Align> {
        match self {
            PendingScroll::Center => Some(egui::Align::Center),
            _ => None,
        }
    }
}

pub struct TreeViewState {
    pub patients_open: Vec<bool>,
    pub studies_open: Vec<Vec<bool>>,
    pub series_open: Vec<Vec<Vec<bool>>>,
    /// Whether the reference children of an instance are expanded.
    /// Key: (pi, si, ri, ii). Only present (and true) when explicitly opened.
    pub refs_open: HashMap<(usize, usize, usize, usize), bool>,
    /// Pending scroll-to-selection request, honoured on the next render.
    pub scroll_to_selection: PendingScroll,
}

impl TreeViewState {
    pub fn from_patients(patients: &[Patient]) -> Self {
        Self {
            patients_open: vec![false; patients.len()],
            studies_open: patients
                .iter()
                .map(|p| vec![false; p.studies.len()])
                .collect(),
            series_open: patients
                .iter()
                .map(|p| {
                    p.studies
                        .iter()
                        .map(|s| vec![false; s.series.len()])
                        .collect()
                })
                .collect(),
            refs_open: HashMap::new(),
            scroll_to_selection: PendingScroll::None,
        }
    }
}

// ---------------------------------------------------------------------------
// Patient label formatting
// ---------------------------------------------------------------------------

/// Turn a DICOM PN value ("Family^Given^Middle^Prefix^Suffix") into a readable
/// "Given Family" string, dropping the `^` component separators. Falls back to
/// the raw value (trimmed of trailing separators) when it isn't in PN form.
pub(crate) fn format_person_name(raw: &str) -> String {
    let mut parts = raw.split('^');
    let family = parts.next().unwrap_or("").trim();
    let given = parts.next().unwrap_or("").trim();
    match (family.is_empty(), given.is_empty()) {
        (false, false) => format!("{family}, {given}"),
        (false, true) => family.to_owned(),
        (true, false) => given.to_owned(),
        // No usable components – strip any leftover carets so they aren't shown.
        (true, true) => raw.replace('^', " ").trim().to_owned(),
    }
}

/// Format sex and birth date as a trailing label segment, e.g.
/// " · M · 1985 March 12". Returns `None` when neither is available.
fn format_sex_birth(sex: &str, birth_date: &str) -> Option<String> {
    let mut segs: Vec<String> = Vec::new();
    let sex = sex.trim();
    if !sex.is_empty() {
        segs.push(sex.to_owned());
    }
    if let Some(bd) = format_birth_date(birth_date) {
        segs.push(bd);
    }
    if segs.is_empty() {
        None
    } else {
        Some(format!(" · {}", segs.join(" · ")))
    }
}

/// Format a DICOM DA value (YYYYMMDD) as "year, month-in-letters, day",
/// e.g. "1985 March 12". Returns `None` if the value isn't a valid date.
fn format_birth_date(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() != 8 || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let year = &s[0..4];
    let month: usize = s[4..6].parse().ok()?;
    let day: usize = s[6..8].parse().ok()?;
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "June", "July", "Aug", "Sept", "Oct", "Nov", "Dec",
    ];
    let month_name = MONTHS.get(month.checked_sub(1)?)?;
    Some(format!("{day} {month_name} {year}"))
}

// ---------------------------------------------------------------------------
// Series "view" context-menu entries
// ---------------------------------------------------------------------------

/// The modality-appropriate "view" entries at the top of a series context menu.
///
/// What (if anything) a series can be viewed as comes from
/// [`crate::backend::series_viewer`]; a series whose modality has no viewer
/// (SR, PR, …) gets no entry at all rather than one that opens an empty tab.
fn series_view_entries(
    ui: &mut Ui,
    actions: &mut Vec<TreeAction>,
    pi: usize,
    si: usize,
    ri: usize,
    series: &crate::backend::Series,
) {
    use crate::backend::SeriesViewer;

    let Some(viewer) = crate::backend::series_viewer(&series.modality) else {
        return;
    };
    match viewer {
        // Whole-series viewers: the dispatcher routes ViewSeries by modality.
        SeriesViewer::ImageStack | SeriesViewer::Segmentation | SeriesViewer::RtImageSet => {
            let label = match viewer {
                SeriesViewer::Segmentation => "View Segmentation",
                SeriesViewer::RtImageSet => "View RT Images",
                _ => "View Series",
            };
            if ui.button(label).clicked() {
                actions.push(TreeAction::ViewSeries(pi, si, ri));
                ui.close();
            }
        }
        SeriesViewer::StructureSet => {
            series_instance_entry(ui, actions, series, "View RT Structure Set", |ii| {
                TreeAction::ViewRtStructureSet(pi, si, ri, ii)
            });
        }
        SeriesViewer::Dose => {
            series_instance_entry(ui, actions, series, "View Dose", |ii| {
                TreeAction::ViewDose { pi, si, ri, ii }
            });
        }
        SeriesViewer::Registration => {
            series_instance_entry(ui, actions, series, "View Registration", |ii| {
                TreeAction::ViewRegistration(pi, si, ri, ii)
            });
        }
        SeriesViewer::KeyObject => {
            series_instance_entry(ui, actions, series, "View", |ii| {
                TreeAction::ViewKeyObjectSelection { pi, si, ri, ii }
            });
        }
        SeriesViewer::RtPlan => {
            series_instance_entry(ui, actions, series, "View MLC Leaves", |ii| {
                TreeAction::ViewMlcLeaves { pi, si, ri, ii }
            });
            series_instance_entry(ui, actions, series, "View Dose References", |ii| {
                TreeAction::ViewDoseReferences { pi, si, ri, ii }
            });
        }
    }
}

/// One series-level entry for a viewer that works on a *single* instance
/// (RTSTRUCT, RTDOSE, REG, KO, RTPLAN). With exactly one instance it acts
/// directly; with several it opens a submenu listing them. While the instances
/// are not loaded yet there is nothing to address, so the entry is disabled and
/// says what to do about it.
fn series_instance_entry(
    ui: &mut Ui,
    actions: &mut Vec<TreeAction>,
    series: &crate::backend::Series,
    label: &str,
    make_action: impl Fn(usize) -> TreeAction,
) {
    if series.load_state != LoadState::Loaded {
        ui.add_enabled(false, egui::Button::new(label))
            .on_disabled_hover_text("Expand the series to load its instances first.");
        return;
    }
    match series.instances.len() {
        0 => {}
        1 => {
            if ui.button(label).clicked() {
                actions.push(make_action(0));
                ui.close();
            }
        }
        _ => {
            ui.menu_button(label, |ui| {
                for (ii, instance) in series.instances.iter().enumerate() {
                    let uid = &instance.sop_instance_uid;
                    let uid_tail = &uid[uid.len().saturating_sub(8)..];
                    let entry = format!("#{} […{}]", instance.instance_number, uid_tail);
                    if ui.button(entry).clicked() {
                        actions.push(make_action(ii));
                        ui.close();
                    }
                }
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Row "more actions" (⋮) affordance
// ---------------------------------------------------------------------------

/// Width of the ⋮ button trailing every tree row's label.
const ROW_MENU_SIZE: f32 = 14.0;

/// Allocate, hit-test and paint a row's ⋮ ("more actions") button.
///
/// The slot is allocated on *every* row unconditionally, so no row ever changes
/// width and nothing reflows as the pointer moves; only the glyph is conditional.
/// It appears when the row is hovered, is the current selection, or has its menu
/// open — which means an invisible ⋮ can never sit under the pointer, since
/// pointing at it necessarily hovers the row.
///
/// Takes the *label's* response so the button stays visible while the pointer
/// travels from the label onto the button itself (hovering the button clears the
/// label's `hovered()`, which alone would make the glyph flicker out).
fn row_menu_button(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    label_resp: &egui::Response,
    selected: bool,
) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(ROW_MENU_SIZE), Sense::hover());
    let resp = ui.interact(rect, ui.scope_id().with(id_salt), Sense::click());
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    if selected || open || label_resp.hovered() || resp.hovered() {
        let hot = resp.hovered() || open;
        let color = if hot {
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let hover_bg = resp
            .hovered()
            .then(|| ui.visuals().widgets.hovered.weak_bg_fill);
        crate::ui::tab_strip::paint_kebab(ui, rect, color, hover_bg);
    }
    resp.on_hover_text("More actions (or right-click the row)")
}

/// Wire a row's two menu routes — right-click anywhere on the row label, and
/// the row's ⋮ button — to one shared menu body, so the routes cannot drift.
///
/// Also used by the Series Overview cards, which offer the same two routes onto
/// the same `series_menu` body.
/// Make a row's label a drag source when `draggable` (the split Tree View,
/// plan-81 §4). A press that does not move past egui's drag threshold stays a
/// click, so selecting, double-clicking and the context menu work as before.
fn drag_source(
    resp: egui::Response,
    draggable: bool,
    actions: &mut Vec<TreeAction>,
    (pi, si, ri, ii): (usize, Option<usize>, Option<usize>, Option<usize>),
) -> egui::Response {
    if !draggable {
        return resp;
    }
    let resp = resp.interact(Sense::drag());
    if resp.drag_started() {
        actions.push(TreeAction::DragStarted { pi, si, ri, ii });
    }
    resp
}

pub(crate) fn wire_row_menu(
    label_resp: &egui::Response,
    menu_resp: &egui::Response,
    mut body: impl FnMut(&mut Ui),
) {
    label_resp.context_menu(&mut body);
    egui::Popup::menu(menu_resp).show(&mut body);
}

// ---------------------------------------------------------------------------
// Per-level menu bodies
// ---------------------------------------------------------------------------
//
// Each level's menu lives in exactly one function, called from all three routes
// that can raise it: the row's right-click menu, the row's ⋮ button, and the
// menu bar's "Actions" entry (via `selection_menu`). Adding an entry in one
// place therefore adds it everywhere; there is no copy to keep in sync.

pub fn patient_menu(
    ui: &mut Ui,
    actions: &mut Vec<TreeAction>,
    pi: usize,
    patient: &Patient,
    reload: ReloadState<'_>,
    has_fhir_backend: bool,
    has_delete_backend: bool,
) {
    // First entry, so it reaches the row menu, the kebab button and the
    // Actions menu at once (plan-47 §4.7).
    if reload_button(
        ui,
        "Reload patient",
        "Ask the archive about this patient again and merge what changed into \
         the tree, keeping your expansion and selection.",
        reload_blocked(
            &patient.patient_id,
            reload.loading_patients,
            reload.reloading,
        ),
    ) {
        actions.push(TreeAction::ReloadPatient { pi });
    }
    ui.separator();
    if ui.button("Search…").clicked() {
        actions.push(TreeAction::OpenSearch {
            pi,
            si: None,
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if ui.button("Patient Overview").clicked() {
        actions.push(TreeAction::ViewPatientOverview { pi });
        ui.close();
    }
    if has_fhir_backend && ui.button("Create Notification").clicked() {
        actions.push(TreeAction::CreateNotification { pi, si: None });
        ui.close();
    }
    ui.separator();
    if ui.button("Trans-Move…").clicked() {
        actions.push(TreeAction::OpenTransMove {
            pi,
            si: None,
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if ui
        .button("Select instances…")
        .on_hover_text(
            "Pick instances from this scope, then send, zip or modify only those. \
             Nothing is downloaded until you do.",
        )
        .clicked()
    {
        actions.push(TreeAction::OpenSelection {
            pi,
            si: None,
            ri: None,
        });
        ui.close();
    }
    if ui
        .button("Download…")
        .on_hover_text(
            "Copy these files into a folder on disk. The folder structure is \
             set in Settings \u{2192} General \u{2192} Downloads.",
        )
        .clicked()
    {
        actions.push(TreeAction::Download {
            pi,
            si: None,
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if ui.button("Create Zip file…").clicked() {
        actions.push(TreeAction::CreateZip {
            pi,
            si: None,
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if ui.button("Modify / Anonymize…").clicked() {
        actions.push(TreeAction::Anonymize {
            pi,
            si: None,
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if has_delete_backend {
        ui.separator();
        if ui.button("Delete").clicked() {
            actions.push(TreeAction::DeleteScope {
                pi,
                si: None,
                ri: None,
                ii: None,
            });
            ui.close();
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn study_menu(
    ui: &mut Ui,
    actions: &mut Vec<TreeAction>,
    pi: usize,
    si: usize,
    patient_id: &str,
    reload: ReloadState<'_>,
    has_fhir_backend: bool,
    has_delete_backend: bool,
) {
    // The same machinery narrowed: one study's row, its series list, and the
    // instances of the series that were loaded (plan-47 phase 4).
    if reload_button(
        ui,
        "Reload study",
        "Ask the archive about this study again and merge what changed into the \
         tree, keeping your expansion and selection.",
        reload_blocked(patient_id, reload.loading_patients, reload.reloading),
    ) {
        actions.push(TreeAction::ReloadStudy { pi, si });
    }
    ui.separator();
    if ui.button("Search…").clicked() {
        actions.push(TreeAction::OpenSearch {
            pi,
            si: Some(si),
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if has_fhir_backend {
        if ui.button("View ImagingStudy").clicked() {
            actions.push(TreeAction::ViewImagingStudy { pi, si });
            ui.close();
        }
        if ui.button("Create Notification").clicked() {
            actions.push(TreeAction::CreateNotification { pi, si: Some(si) });
            ui.close();
        }
    }
    ui.separator();
    if ui.button("Trans-Move…").clicked() {
        actions.push(TreeAction::OpenTransMove {
            pi,
            si: Some(si),
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if ui
        .button("Select instances…")
        .on_hover_text(
            "Pick instances from this scope, then send, zip or modify only those. \
             Nothing is downloaded until you do.",
        )
        .clicked()
    {
        actions.push(TreeAction::OpenSelection {
            pi,
            si: Some(si),
            ri: None,
        });
        ui.close();
    }
    if ui
        .button("Download…")
        .on_hover_text(
            "Copy these files into a folder on disk. The folder structure is \
             set in Settings \u{2192} General \u{2192} Downloads.",
        )
        .clicked()
    {
        actions.push(TreeAction::Download {
            pi,
            si: Some(si),
            ri: None,
            ii: None,
        });
        ui.close();
    }
    ui.separator();
    if ui.button("Create DicomLocator").clicked() {
        actions.push(TreeAction::CreateDicomLocator {
            pi,
            si,
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if ui.button("Extract Data…").clicked() {
        actions.push(TreeAction::ExtractDataStudy { pi, si });
        ui.close();
    }
    if ui.button("Create Zip file…").clicked() {
        actions.push(TreeAction::CreateZip {
            pi,
            si: Some(si),
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if ui.button("Modify / Anonymize…").clicked() {
        actions.push(TreeAction::Anonymize {
            pi,
            si: Some(si),
            ri: None,
            ii: None,
        });
        ui.close();
    }
    if has_delete_backend {
        ui.separator();
        if ui.button("Delete").clicked() {
            actions.push(TreeAction::DeleteScope {
                pi,
                si: Some(si),
                ri: None,
                ii: None,
            });
            ui.close();
        }
    }
}

pub fn series_menu(
    ui: &mut Ui,
    actions: &mut Vec<TreeAction>,
    pi: usize,
    si: usize,
    ri: usize,
    series: &crate::backend::Series,
    has_delete_backend: bool,
) {
    series_view_entries(ui, actions, pi, si, ri, series);
    if ui.button("Search…").clicked() {
        actions.push(TreeAction::OpenSearch {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: None,
        });
        ui.close();
    }
    ui.separator();
    if ui.button("Trans-Move…").clicked() {
        actions.push(TreeAction::OpenTransMove {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: None,
        });
        ui.close();
    }
    if ui
        .button("Select instances…")
        .on_hover_text(
            "Pick instances from this scope, then send, zip or modify only those. \
             Nothing is downloaded until you do.",
        )
        .clicked()
    {
        actions.push(TreeAction::OpenSelection {
            pi,
            si: Some(si),
            ri: Some(ri),
        });
        ui.close();
    }
    if ui
        .button("Download…")
        .on_hover_text(
            "Copy these files into a folder on disk. The folder structure is \
             set in Settings \u{2192} General \u{2192} Downloads.",
        )
        .clicked()
    {
        actions.push(TreeAction::Download {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: None,
        });
        ui.close();
    }
    ui.separator();
    if ui.button("Create DicomLocator").clicked() {
        actions.push(TreeAction::CreateDicomLocator {
            pi,
            si,
            ri: Some(ri),
            ii: None,
        });
        ui.close();
    }
    if ui.button("Extract Data…").clicked() {
        actions.push(TreeAction::ExtractDataSeries { pi, si, ri });
        ui.close();
    }
    if ui.button("Create Zip file…").clicked() {
        actions.push(TreeAction::CreateZip {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: None,
        });
        ui.close();
    }
    if ui.button("Modify / Anonymize…").clicked() {
        actions.push(TreeAction::Anonymize {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: None,
        });
        ui.close();
    }
    if has_delete_backend {
        ui.separator();
        if ui.button("Delete").clicked() {
            actions.push(TreeAction::DeleteScope {
                pi,
                si: Some(si),
                ri: Some(ri),
                ii: None,
            });
            ui.close();
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn instance_menu(
    ui: &mut Ui,
    actions: &mut Vec<TreeAction>,
    pi: usize,
    si: usize,
    ri: usize,
    ii: usize,
    instance: &crate::backend::Instance,
    modality: &str,
    open_attribute_files: &[(String, String)],
    picked: usize,
    has_ref_backend: bool,
    has_delete_backend: bool,
) {
    // Instances picked with Ctrl/Shift-click (plan-67 §7). First, because
    // every other entry acts on this one instance only.
    if picked > 0 {
        if ui
            .button(format!("Select instances ({picked})…"))
            .on_hover_text(
                "Open the instances picked with Ctrl/Shift-click as a selection, \
                 then send, zip or modify only those.",
            )
            .clicked()
        {
            actions.push(TreeAction::OpenMultiSelection);
            ui.close();
        }
        if has_ref_backend
            && ui
                .button(format!("Select ({picked}) with references…"))
                .on_hover_text(
                    "Pick these instances and everything they reference (plan, \
                     structure set, images, …), then send, zip or modify them together.",
                )
                .clicked()
        {
            actions.push(TreeAction::SelectPickedWithReferences);
            ui.close();
        }
        ui.separator();
    }
    // "View Registration" only for (Deformable) Spatial Registration Storage.
    if matches!(
        instance.sop_class_uid.as_str(),
        "1.2.840.10008.5.1.4.1.1.66.1" | "1.2.840.10008.5.1.4.1.1.66.3"
    ) {
        if ui.button("View Registration").clicked() {
            actions.push(TreeAction::ViewRegistration(pi, si, ri, ii));
            ui.close();
        }
        ui.separator();
    }
    if crate::backend::is_rtstruct(modality) {
        if ui.button("View RT Structure Set").clicked() {
            actions.push(TreeAction::ViewRtStructureSet(pi, si, ri, ii));
            ui.close();
        }
        if ui
            .button("Create Phantom from Structure Set...")
            .on_hover_text(
                "A synthetic CT built from this structure set's External and \
                 ROIs, in the phantom form",
            )
            .clicked()
        {
            actions.push(TreeAction::PhantomFromStructureSet(pi, si, ri, ii));
            ui.close();
        }
        ui.separator();
    }
    if crate::backend::is_segmentation(modality) {
        if ui.button("View Segmentation").clicked() {
            actions.push(TreeAction::ViewSegmentation(pi, si, ri, ii));
            ui.close();
        }
        ui.separator();
    }
    if crate::backend::is_rtplan(modality) {
        if ui.button("View MLC Leaves").clicked() {
            actions.push(TreeAction::ViewMlcLeaves { pi, si, ri, ii });
            ui.close();
        }
        if ui.button("View Dose References").clicked() {
            actions.push(TreeAction::ViewDoseReferences { pi, si, ri, ii });
            ui.close();
        }
        ui.separator();
    }
    if crate::backend::is_rtdose(modality) {
        if ui.button("View Dose").clicked() {
            actions.push(TreeAction::ViewDose { pi, si, ri, ii });
            ui.close();
        }
        ui.separator();
    }
    // "View" on a Key Object Selection: composite its referenced content into an
    // MPR viewer tab.
    if crate::backend::is_kos(modality) {
        if ui.button("View").clicked() {
            actions.push(TreeAction::ViewKeyObjectSelection { pi, si, ri, ii });
            ui.close();
        }
        ui.separator();
    }
    // An Encapsulated PDF is told by its SOP Class, not its modality (plan-63
    // §2). Double-click previews it, so the raw attribute tree needs an entry
    // here too.
    let is_pdf =
        crate::dicomhelper::encapsulated_doc::is_encapsulated_pdf(&instance.sop_class_uid, None);
    if is_pdf {
        if ui.button("Preview PDF").clicked() {
            actions.push(TreeAction::PreviewPdf(pi, si, ri, ii));
            ui.close();
        }
        if ui.button("Open in PDF viewer").clicked() {
            actions.push(TreeAction::OpenPdfExternally(pi, si, ri, ii));
            ui.close();
        }
        ui.separator();
    }
    // "View DICOM attributes" for SR and PDF instances so the raw attribute
    // tree is still accessible.
    if is_pdf || crate::backend::is_structured_report(modality) {
        if ui.button("View DICOM attributes").clicked() {
            actions.push(TreeAction::ViewInstanceAttributes(pi, si, ri, ii));
            ui.close();
        }
        ui.separator();
    }
    if ui.button("Search…").clicked() {
        actions.push(TreeAction::OpenSearch {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: Some(ii),
        });
        ui.close();
    }
    ui.separator();
    // Needs the local reference index, like Delete tree.
    if has_ref_backend
        && ui
            .button("Select with references…")
            .on_hover_text(
                "Pick this instance and everything it references (plan, structure \
                 set, images, …), then send, zip or modify them together.",
            )
            .clicked()
    {
        actions.push(TreeAction::SelectWithReferences { pi, si, ri, ii });
        ui.close();
    }
    if ui.button("Trans-Move…").clicked() {
        actions.push(TreeAction::OpenTransMove {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: Some(ii),
        });
        ui.close();
    }
    if ui
        .button("Download…")
        .on_hover_text(
            "Copy these files into a folder on disk. The folder structure is \
             set in Settings \u{2192} General \u{2192} Downloads.",
        )
        .clicked()
    {
        actions.push(TreeAction::Download {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: Some(ii),
        });
        ui.close();
    }
    ui.separator();
    if ui.button("Set as Diff File A").clicked() {
        actions.push(TreeAction::SelectDiffBase(pi, si, ri, ii));
        ui.close();
    }
    if ui.button("Compare with Diff File A").clicked() {
        actions.push(TreeAction::CompareWithDiffBase(pi, si, ri, ii));
        ui.close();
    }
    if !open_attribute_files.is_empty() {
        ui.separator();
        ui.menu_button("Diff against open file", |ui| {
            for (open_uid, open_label) in open_attribute_files {
                if ui.button(open_label).clicked() {
                    actions.push(TreeAction::CompareWithOpenFile(
                        pi,
                        si,
                        ri,
                        ii,
                        open_uid.clone(),
                    ));
                    ui.close();
                }
            }
        });
    }
    ui.separator();
    if ui.button("Create DicomLocator").clicked() {
        actions.push(TreeAction::CreateDicomLocator {
            pi,
            si,
            ri: Some(ri),
            ii: Some(ii),
        });
        ui.close();
    }
    if has_ref_backend && ui.button("Create FileLocator").clicked() {
        actions.push(TreeAction::CreateFileLocator { pi, si, ri, ii });
        ui.close();
    }
    // Same filesystem-only gate as "Create FileLocator": both answer "where is
    // this file", one by copying the path and one by showing it.
    if has_ref_backend && ui.button(crate::reveal::reveal_label()).clicked() {
        actions.push(TreeAction::RevealInFileManager { pi, si, ri, ii });
        ui.close();
    }
    ui.separator();
    if ui.button("Create Zip file…").clicked() {
        actions.push(TreeAction::CreateZip {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: Some(ii),
        });
        ui.close();
    }
    if ui.button("Modify / Anonymize…").clicked() {
        actions.push(TreeAction::Anonymize {
            pi,
            si: Some(si),
            ri: Some(ri),
            ii: Some(ii),
        });
        ui.close();
    }
    if has_delete_backend {
        ui.separator();
        if ui.button("Delete").clicked() {
            actions.push(TreeAction::DeleteScope {
                pi,
                si: Some(si),
                ri: Some(ri),
                ii: Some(ii),
            });
            ui.close();
        }
        // Delete tree needs the local reference index (filesystem only).
        if has_ref_backend && ui.button("Delete tree").clicked() {
            actions.push(TreeAction::DeleteTree { pi, si, ri, ii });
            ui.close();
        }
    }
}

/// The menu for whatever the tree currently has selected — the menu bar's
/// "Actions" entry, which is the same content the selected row's right-click
/// menu and ⋮ button show.
///
/// A context menu should never be the *only* route to a command; this is the
/// durable one. Returns `false` when the selection addresses nothing (stale or
/// empty), in which case nothing was drawn and the caller should show the entry
/// disabled.
#[allow(clippy::too_many_arguments)]
pub fn selection_menu(
    ui: &mut Ui,
    patients: &[Patient],
    selection: &TreeSelection,
    multi: &MultiSelection,
    open_attribute_files: &[(String, String)],
    reload: ReloadState<'_>,
    has_ref_backend: bool,
    has_delete_backend: bool,
    has_fhir_backend: bool,
    actions: &mut Vec<TreeAction>,
) -> bool {
    let Some(pi) = selection.patient_idx else {
        return false;
    };
    let Some(patient) = patients.get(pi) else {
        return false;
    };
    let Some(si) = selection.study_idx else {
        patient_menu(
            ui,
            actions,
            pi,
            patient,
            reload,
            has_fhir_backend,
            has_delete_backend,
        );
        return true;
    };
    let Some(study) = patient.studies.get(si) else {
        return false;
    };
    let Some(ri) = selection.series_idx else {
        study_menu(
            ui,
            actions,
            pi,
            si,
            &patient.patient_id,
            reload,
            has_fhir_backend,
            has_delete_backend,
        );
        return true;
    };
    let Some(series) = study.series.get(ri) else {
        return false;
    };
    let Some(ii) = selection.instance_idx else {
        series_menu(ui, actions, pi, si, ri, series, has_delete_backend);
        return true;
    };
    let Some(instance) = series.instances.get(ii) else {
        return false;
    };
    instance_menu(
        ui,
        actions,
        pi,
        si,
        ri,
        ii,
        instance,
        &series.modality,
        open_attribute_files,
        multi.len(),
        has_ref_backend,
        has_delete_backend,
    );
    true
}

/// A label for the current selection, used to title the "Actions" menu so it is
/// obvious *what* the entries will act on.
pub fn selection_scope_label(selection: &TreeSelection) -> &'static str {
    match selection.level() {
        SelectionLevel::None => "nothing selected",
        SelectionLevel::Patient => "Patient",
        SelectionLevel::Study => "Study",
        SelectionLevel::Series => "Series",
        SelectionLevel::Instance => "Instance",
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Returns the list of actions the caller should handle (lazy loads + instance activation).
#[allow(clippy::too_many_arguments)]
pub fn show_tree(
    ui: &mut Ui,
    patients: &[Patient],
    state: &mut TreeViewState,
    selection: &mut TreeSelection,
    multi: &mut MultiSelection,
    open_attribute_files: &[(String, String)],
    search_marks: &SearchMarks,
    changed: &ChangeMarks<'_>,
    loading_patients: bool,
    instance_refs: &HashMap<String, InstanceReferences>,
    has_ref_backend: bool,
    has_delete_backend: bool,
    has_fhir_backend: bool,
    draggable: bool,
) -> Vec<TreeAction> {
    let reload = ReloadState {
        loading_patients,
        reloading: changed.reloading,
    };
    let mut actions: Vec<TreeAction> = Vec::new();

    // Auto-query series instances: once a study is expanded and its series are
    // listed, fetch each series' instances automatically (up to a limit), one at
    // a time in tree order. `any_series_loading` is global and we issue at most
    // one load per frame, which serialises the whole thing — a new instance query
    // never starts while any (auto or user-initiated) is in flight.
    const MAX_AUTO_QUERY_SERIES: usize = 20;
    let any_series_loading = patients.iter().any(|p| {
        p.studies.iter().any(|s| {
            s.series
                .iter()
                .any(|se| se.load_state == LoadState::Loading)
        })
    });
    let mut auto_query_issued = false;

    if let Some(c) = crate::ui::text_colors::resolved().tree_default {
        ui.style_mut().visuals.override_text_color = Some(c);
    }

    // Shift+F10 opens the context menu of the selected row (the dedicated
    // keyboard menu/apps key is not delivered by egui-winit, so Shift+F10 is
    // the standard stand-in). Scoped to the hovered tree, like the other tree
    // shortcuts. Consumed here; each row opens its own popup when selected.
    let mut open_selection_menu = !ui.ctx().egui_wants_keyboard_input()
        && ui.rect_contains_pointer(ui.max_rect())
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10));
    // Escape drops the Ctrl/Shift-click picks, under the same scoping.
    if !multi.is_empty()
        && !ui.ctx().egui_wants_keyboard_input()
        && ui.rect_contains_pointer(ui.max_rect())
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        multi.clear();
    }
    let multi_count = multi.len();

    egui::ScrollArea::vertical()
        .id_salt("tree_scroll")
        // Fill the panel so the scrollbar sits at its right edge (next to the
        // splitter), not right after the widest row.
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (pi, patient) in patients.iter().enumerate() {
                // ── Patient row ──────────────────────────────────────────
                let mut patient_label = format!(
                    "👤 {} [{}]",
                    format_person_name(&patient.patient_name),
                    patient.patient_id
                );
                if let Some(extra) = format_sex_birth(&patient.sex, &patient.birth_date) {
                    patient_label.push_str(&extra);
                }
                let patient_selected =
                    selection.patient_idx == Some(pi) && selection.study_idx.is_none();

                let pat_open = state.patients_open[pi];
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Button::selectable(
                            false,
                            if pat_open { "▾" } else { "▸" },
                        ))
                        .on_hover_text("Query Studies...")
                        .clicked()
                    {
                        state.patients_open[pi] = !state.patients_open[pi];
                        if state.patients_open[pi] {
                            actions.push(TreeAction::MarkSeen {
                                patient_id: patient.patient_id.clone(),
                                study_uid: None,
                                series_uid: None,
                            });
                        }
                    }
                    if search_marks.active && search_marks.patients.contains(&pi) {
                        ui.label(RichText::new("●").color(SEARCH_HIT_COLOR).small());
                    }
                    if changed.patients.contains(&patient.patient_id) {
                        ui.label(RichText::new("✚").color(CHANGED_COLOR).small())
                            .on_hover_text(CHANGED_PATIENT_HINT);
                    }
                    // The in-flight affordance, the same spinner the tree
                    // already draws at study and series level (plan-47 §4.7).
                    if changed.reloading.contains(&patient.patient_id) {
                        ui.add(egui::Spinner::new().size(14.0))
                            .on_hover_text("Reloading this patient…");
                    }
                    let resp = ui.selectable_label(patient_selected, &patient_label);
                    let resp = drag_source(resp, draggable, &mut actions, (pi, None, None, None));
                    if patient_selected && state.scroll_to_selection != PendingScroll::None {
                        resp.scroll_to_me(state.scroll_to_selection.align());
                        state.scroll_to_selection = PendingScroll::None;
                    }
                    if patient_selected && open_selection_menu {
                        egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&resp));
                        open_selection_menu = false;
                    }
                    if resp.clicked() {
                        *selection = TreeSelection {
                            patient_idx: Some(pi),
                            ..Default::default()
                        };
                        multi.clear();
                    }
                    if resp.double_clicked() {
                        state.patients_open[pi] = !state.patients_open[pi];
                        if state.patients_open[pi] {
                            actions.push(TreeAction::MarkSeen {
                                patient_id: patient.patient_id.clone(),
                                study_uid: None,
                                series_uid: None,
                            });
                        }
                    }
                    if ui
                        .small_button("👁")
                        .on_hover_text("Patient Overview")
                        .clicked()
                    {
                        actions.push(TreeAction::ViewPatientOverview { pi });
                    }
                    let menu_resp = row_menu_button(ui, ("pat_menu", pi), &resp, patient_selected);
                    wire_row_menu(&resp, &menu_resp, |ui| {
                        patient_menu(
                            ui,
                            &mut actions,
                            pi,
                            patient,
                            reload,
                            has_fhir_backend,
                            has_delete_backend,
                        );
                    });
                });

                if !state.patients_open[pi] {
                    continue;
                }

                // ── Studies ──────────────────────────────────────────────
                let study_count = patient.studies.len();
                for si in 0..study_count {
                    let study = &patient.studies[si];
                    let study_label =
                        format!("📋 {} – {}", study.study_date, study.study_description);
                    let study_selected = selection.patient_idx == Some(pi)
                        && selection.study_idx == Some(si)
                        && selection.series_idx.is_none();

                    let stu_open = state.studies_open[pi][si];
                    ui.indent(format!("pat{pi}stu{si}"), |ui| {
                        ui.horizontal(|ui| {
                            let expand_clicked = ui
                                .add(egui::Button::selectable(
                                    false,
                                    if stu_open { "▾" } else { "▸" },
                                ))
                                .on_hover_text("Query Series...")
                                .clicked();
                            if search_marks.active && search_marks.studies.contains(&(pi, si)) {
                                ui.label(RichText::new("●").color(SEARCH_HIT_COLOR).small());
                            }
                            if changed.studies.contains(&study.study_instance_uid) {
                                ui.label(RichText::new("✚").color(CHANGED_COLOR).small())
                                    .on_hover_text(CHANGED_HINT);
                            }
                            let resp = ui.selectable_label(study_selected, &study_label);
                            let resp = drag_source(
                                resp,
                                draggable,
                                &mut actions,
                                (pi, Some(si), None, None),
                            );
                            if study_selected && state.scroll_to_selection != PendingScroll::None {
                                resp.scroll_to_me(state.scroll_to_selection.align());
                                state.scroll_to_selection = PendingScroll::None;
                            }
                            if study_selected && open_selection_menu {
                                egui::Popup::open_id(
                                    ui.ctx(),
                                    egui::Popup::default_response_id(&resp),
                                );
                                open_selection_menu = false;
                            }
                            // Spinner shown while series are loading
                            if study.load_state == LoadState::Loading {
                                ui.add(egui::Spinner::new().size(14.0));
                            }
                            if resp.clicked() {
                                *selection = TreeSelection {
                                    patient_idx: Some(pi),
                                    study_idx: Some(si),
                                    series_idx: None,
                                    instance_idx: None,
                                };
                                multi.clear();
                            }
                            let menu_resp =
                                row_menu_button(ui, ("stu_menu", pi, si), &resp, study_selected);
                            wire_row_menu(&resp, &menu_resp, |ui| {
                                study_menu(
                                    ui,
                                    &mut actions,
                                    pi,
                                    si,
                                    &patient.patient_id,
                                    reload,
                                    has_fhir_backend,
                                    has_delete_backend,
                                );
                            });

                            let mut will_open = state.studies_open[pi][si];
                            if expand_clicked {
                                will_open = !will_open;
                            }
                            if resp.clicked() {
                                // Single-click should behave like opening/selecting this node.
                                will_open = true;
                            }
                            if resp.double_clicked() {
                                will_open = !will_open;
                            }

                            if will_open != state.studies_open[pi][si] {
                                state.studies_open[pi][si] = will_open;
                                if will_open {
                                    // Expanding is how the user says "I have
                                    // seen this" (plan-47 §4.3.1).
                                    actions.push(TreeAction::MarkSeen {
                                        patient_id: patient.patient_id.clone(),
                                        study_uid: Some(study.study_instance_uid.clone()),
                                        series_uid: None,
                                    });
                                }
                            }
                            if will_open && study.load_state == LoadState::NotLoaded {
                                actions.push(TreeAction::LoadSeries(pi, si));
                            }
                        });
                        if !state.studies_open[pi][si] {
                            return;
                        }

                        // ── Series ───────────────────────────────────────────
                        let series_count = study.series.len();

                        // A study the archive answered with nothing. Left
                        // unsaid, an expanded-but-empty row reads as "still
                        // loading" or as a bug — and with plan-46 it is a row a
                        // *stored* tree may be offering for a study the archive
                        // no longer has (plan-46 §9.1).
                        if series_count == 0 && study.load_state == LoadState::Loaded {
                            ui.indent(format!("pat{pi}stu{si}empty"), |ui| {
                                ui.label(RichText::new(EMPTY_STUDY_NOTE).weak().small())
                                    .on_hover_text(EMPTY_STUDY_HINT);
                            });
                        }

                        // Auto-query instances for the series of this study, one
                        // at a time in tree order, once the study is fully loaded
                        // (so the final series count is known) and small enough.
                        //
                        // Only fetch series whose instance count is not already
                        // known from the series-level query (NumberOfSeriesRelated-
                        // Instances, 0020,1209). When the server reports that count
                        // the tree label uses it directly, so eagerly retrieving the
                        // instances just to display the count is wasted traffic — on
                        // a DICOMweb→DIMSE gateway each such query escalates to a
                        // per-series retrieval. Series without a reported count still
                        // fall back to an instance query.
                        if !any_series_loading
                            && !auto_query_issued
                            && study.load_state == LoadState::Loaded
                            && series_count <= MAX_AUTO_QUERY_SERIES
                            && let Some(ri) = (0..series_count).find(|&ri| {
                                study.series[ri].load_state == LoadState::NotLoaded
                                    && study.series[ri]
                                        .number_of_series_related_instances
                                        .is_none()
                            })
                        {
                            actions.push(TreeAction::LoadInstances(pi, si, ri));
                            auto_query_issued = true;
                        }

                        for ri in 0..series_count {
                            let series = &patient.studies[si].series[ri];
                            // Once instances are loaded their count is authoritative;
                            // before that, fall back to the server-reported count.
                            // When neither is known, omit the count entirely rather
                            // than showing a misleading "(0 …)".
                            let instance_count = if series.load_state == LoadState::Loaded {
                                Some(series.instances.len())
                            } else {
                                series.number_of_series_related_instances
                            };
                            let series_label = match instance_count {
                                Some(n) => format!(
                                    "📁 [{}] {} – {} ({} instances)",
                                    series.modality,
                                    series.series_number,
                                    series.series_description,
                                    n
                                ),
                                None => format!(
                                    "📁 [{}] {} – {}",
                                    series.modality,
                                    series.series_number,
                                    series.series_description
                                ),
                            };
                            let ser_selected = selection.patient_idx == Some(pi)
                                && selection.study_idx == Some(si)
                                && selection.series_idx == Some(ri)
                                && selection.instance_idx.is_none();

                            let ser_open = state.series_open[pi][si][ri];
                            ui.indent(format!("stu{pi}{si}ser{ri}"), |ui| {
                                ui.horizontal(|ui| {
                                    let expand_clicked = ui
                                        .add(egui::Button::selectable(
                                            false,
                                            if ser_open { "▾" } else { "▸" },
                                        ))
                                        .on_hover_text("Query Instances...")
                                        .clicked();
                                    if search_marks.active
                                        && search_marks.series.contains(&(pi, si, ri))
                                    {
                                        ui.label(
                                            RichText::new("●").color(SEARCH_HIT_COLOR).small(),
                                        );
                                    }
                                    if changed.series.contains(&series.series_instance_uid) {
                                        ui.label(RichText::new("✚").color(CHANGED_COLOR).small())
                                            .on_hover_text(CHANGED_HINT);
                                    }
                                    let resp = ui.selectable_label(ser_selected, &series_label);
                                    let resp = drag_source(
                                        resp,
                                        draggable,
                                        &mut actions,
                                        (pi, Some(si), Some(ri), None),
                                    );
                                    if ser_selected
                                        && state.scroll_to_selection != PendingScroll::None
                                    {
                                        resp.scroll_to_me(state.scroll_to_selection.align());
                                        state.scroll_to_selection = PendingScroll::None;
                                    }
                                    if ser_selected && open_selection_menu {
                                        egui::Popup::open_id(
                                            ui.ctx(),
                                            egui::Popup::default_response_id(&resp),
                                        );
                                        open_selection_menu = false;
                                    }
                                    // Spinner shown while instances are loading
                                    if series.load_state == LoadState::Loading {
                                        ui.add(egui::Spinner::new().size(14.0));
                                    }
                                    if resp.clicked() {
                                        *selection = TreeSelection {
                                            patient_idx: Some(pi),
                                            study_idx: Some(si),
                                            series_idx: Some(ri),
                                            instance_idx: None,
                                        };
                                        multi.clear();
                                    }
                                    let menu_resp = row_menu_button(
                                        ui,
                                        ("ser_menu", pi, si, ri),
                                        &resp,
                                        ser_selected,
                                    );
                                    wire_row_menu(&resp, &menu_resp, |ui| {
                                        series_menu(
                                            ui,
                                            &mut actions,
                                            pi,
                                            si,
                                            ri,
                                            series,
                                            has_delete_backend,
                                        );
                                    });

                                    let mut will_open = state.series_open[pi][si][ri];
                                    if expand_clicked {
                                        will_open = !will_open;
                                    }
                                    if resp.clicked() {
                                        // Single-click should behave like opening/selecting this node.
                                        will_open = true;
                                    }
                                    if resp.double_clicked() {
                                        will_open = !will_open;
                                    }

                                    if will_open != state.series_open[pi][si][ri] {
                                        state.series_open[pi][si][ri] = will_open;
                                        if will_open {
                                            actions.push(TreeAction::MarkSeen {
                                                patient_id: patient.patient_id.clone(),
                                                study_uid: Some(study.study_instance_uid.clone()),
                                                series_uid: Some(
                                                    series.series_instance_uid.clone(),
                                                ),
                                            });
                                        }
                                    }
                                    if will_open && series.load_state == LoadState::NotLoaded {
                                        actions.push(TreeAction::LoadInstances(pi, si, ri));
                                    }
                                });

                                if !state.series_open[pi][si][ri] {
                                    return;
                                }

                                // ── Instances ────────────────────────────────────
                                let inst_count = patient.studies[si].series[ri].instances.len();
                                // Which parameter the instances are ordered by –
                                // shown in each label. Only imaging series are
                                // sorted, so other modalities keep the UID tail.
                                let instance_sort = crate::backend::is_image_modality(
                                    &series.modality,
                                )
                                .then(|| {
                                    crate::backend::instance_sort_key(
                                        &series.modality,
                                        &series.instances,
                                    )
                                });
                                for ii in 0..inst_count {
                                    let instance = &patient.studies[si].series[ri].instances[ii];
                                    let uid_tail = {
                                        let u = &instance.sop_instance_uid;
                                        &u[u.len().saturating_sub(8)..]
                                    };
                                    use crate::backend::InstanceSort;
                                    let inst_label = match instance_sort {
                                        // Sorted by slice position – show the z value.
                                        Some(InstanceSort::ImagePosition) => format!(
                                            "🖼 Instance #{} [z: {}]",
                                            instance.instance_number,
                                            crate::backend::image_position_z_str(instance)
                                                .unwrap_or_default()
                                        ),
                                        // Sorted by Instance Number – already the label.
                                        Some(InstanceSort::InstanceNumber) => {
                                            format!("🖼 Instance #{}", instance.instance_number)
                                        }
                                        // Sorted by SOP Instance UID (or non-imaging) – show its tail.
                                        Some(InstanceSort::SopInstanceUid) | None => format!(
                                            "🖼 Instance #{} […{}]",
                                            instance.instance_number, uid_tail
                                        ),
                                    };
                                    let inst_selected = selection.patient_idx == Some(pi)
                                        && selection.study_idx == Some(si)
                                        && selection.series_idx == Some(ri)
                                        && selection.instance_idx == Some(ii);
                                    let inst_highlighted =
                                        inst_selected || multi.contains(&instance.sop_instance_uid);

                                    let sop_uid = instance.sop_instance_uid.clone();
                                    let refs = instance_refs.get(&sop_uid);
                                    let key = (pi, si, ri, ii);
                                    let inst_open = has_ref_backend
                                        && *state.refs_open.get(&key).unwrap_or(&false);

                                    ui.indent(format!("ser{pi}{si}{ri}inst{ii}"), |ui| {
                                        let (resp, menu_resp) = ui
                                            .horizontal(|ui| {
                                                if has_ref_backend {
                                                    let arrow =
                                                        if inst_open { "▾" } else { "▸" };
                                                    if ui
                                                        .add(egui::Button::selectable(false, arrow))
                                                        .on_hover_text("Query References...")
                                                        .clicked()
                                                    {
                                                        let open = state
                                                            .refs_open
                                                            .entry(key)
                                                            .or_insert(false);
                                                        *open = !*open;
                                                    }
                                                } else {
                                                    ui.add_space(ui.spacing().interact_size.x);
                                                }
                                                if search_marks.active
                                                    && search_marks
                                                        .instances
                                                        .contains(&(pi, si, ri, ii))
                                                {
                                                    ui.label(
                                                        RichText::new("●")
                                                            .color(SEARCH_HIT_COLOR)
                                                            .small(),
                                                    );
                                                }
                                                let resp = ui.selectable_label(
                                                    inst_highlighted,
                                                    &inst_label,
                                                );
                                                let resp = drag_source(
                                                    resp,
                                                    draggable,
                                                    &mut actions,
                                                    (pi, Some(si), Some(ri), Some(ii)),
                                                );
                                                let menu_resp = row_menu_button(
                                                    ui,
                                                    ("inst_menu", pi, si, ri, ii),
                                                    &resp,
                                                    inst_selected,
                                                );
                                                (resp, menu_resp)
                                            })
                                            .inner;
                                        if inst_selected
                                            && state.scroll_to_selection != PendingScroll::None
                                        {
                                            resp.scroll_to_me(state.scroll_to_selection.align());
                                            state.scroll_to_selection = PendingScroll::None;
                                        }
                                        if inst_selected && open_selection_menu {
                                            egui::Popup::open_id(
                                                ui.ctx(),
                                                egui::Popup::default_response_id(&resp),
                                            );
                                            open_selection_menu = false;
                                        }
                                        wire_row_menu(&resp, &menu_resp, |ui| {
                                            instance_menu(
                                                ui,
                                                &mut actions,
                                                pi,
                                                si,
                                                ri,
                                                ii,
                                                instance,
                                                &series.modality,
                                                open_attribute_files,
                                                multi_count,
                                                has_ref_backend,
                                                has_delete_backend,
                                            );
                                        });
                                        if resp.clicked() {
                                            *selection = TreeSelection {
                                                patient_idx: Some(pi),
                                                study_idx: Some(si),
                                                series_idx: Some(ri),
                                                instance_idx: Some(ii),
                                            };
                                            let mods = ui.input(|i| PickModifiers {
                                                toggle: i.modifiers.command,
                                                range: i.modifiers.shift,
                                            });
                                            multi.click(patient, si, ri, ii, mods);
                                        }
                                        if resp.double_clicked() {
                                            *selection = TreeSelection {
                                                patient_idx: Some(pi),
                                                study_idx: Some(si),
                                                series_idx: Some(ri),
                                                instance_idx: Some(ii),
                                            };
                                            actions.push(TreeAction::InstanceActivated(
                                                pi, si, ri, ii,
                                            ));
                                        }

                                        // ── Reference child nodes ─────────────────────
                                        if inst_open {
                                            show_instance_references(
                                                ui,
                                                pi,
                                                si,
                                                ri,
                                                ii,
                                                refs,
                                                &mut actions,
                                            );
                                        }
                                    });
                                }
                            });
                        }
                    });
                }
            }
        });

    actions
}

// ---------------------------------------------------------------------------
// Reference child nodes (below each instance)
// ---------------------------------------------------------------------------

const AVAILABLE_COLOR: Color32 = Color32::from_rgb(100, 200, 100);
const MISSING_COLOR: Color32 = Color32::from_rgb(200, 80, 80);

fn show_instance_references(
    ui: &mut Ui,
    pi: usize,
    si: usize,
    ri: usize,
    ii: usize,
    refs: Option<&InstanceReferences>,
    actions: &mut Vec<TreeAction>,
) {
    use crate::backend::references::RefsLoadState;

    // Trigger load if not yet started.
    let needs_load = matches!(
        refs,
        None | Some(InstanceReferences {
            load_state: RefsLoadState::NotLoaded,
            ..
        })
    );
    if needs_load {
        actions.push(TreeAction::LoadReferences(pi, si, ri, ii));
    }

    ui.indent(format!("ref_inst{pi}{si}{ri}{ii}"), |ui| {
        match refs.map(|r| &r.load_state) {
            None | Some(RefsLoadState::NotLoaded) | Some(RefsLoadState::Loading) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(RichText::new("Loading references…").weak());
                });
            }
            Some(RefsLoadState::Error(e)) => {
                ui.label(RichText::new(format!("⚠ {e}")).color(Color32::RED));
            }
            Some(RefsLoadState::Loaded) => {
                let r = refs.unwrap();
                if r.from.is_empty() && r.to.is_empty() {
                    ui.label(RichText::new("no references").weak());
                    return;
                }

                // ── Referencing ──────────────────────────────────────────
                if !r.from.is_empty() {
                    ui.label(RichText::new("↗ Referencing:"));
                    for refr in &r.from {
                        let uid_tail = refr.to_sop_instance_uid
                            [refr.to_sop_instance_uid.len().saturating_sub(8)..]
                            .to_owned();
                        let modality = if refr.modality.is_empty() {
                            String::new()
                        } else {
                            format!(" [{}]", refr.modality)
                        };
                        let label = format!("{} -> …{}{}", refr.sequence_name, uid_tail, modality);
                        let color = if refr.available {
                            AVAILABLE_COLOR
                        } else {
                            MISSING_COLOR
                        };
                        let to_uid = refr.to_sop_instance_uid.clone();
                        let available = refr.available;
                        let hover = if available {
                            format!("{}\n{}", refr.to_sop_instance_uid, refr.to_sop_class_uid)
                        } else {
                            format!(
                                "{}\n{}\n(not available locally)",
                                refr.to_sop_instance_uid, refr.to_sop_class_uid
                            )
                        };
                        let study_uid = refr.to_study_instance_uid.clone();
                        let series_uid = refr.to_series_instance_uid.clone();
                        ui.indent(format!("refr{pi}{si}{ri}{ii}{uid_tail}"), |ui| {
                            let resp = ui
                                .add(
                                    egui::Label::new(RichText::new(label).color(color))
                                        .sense(Sense::click()),
                                )
                                .on_hover_text(hover);
                            if resp.double_clicked() && available {
                                actions.push(TreeAction::NavigateToSop {
                                    sop_uid: to_uid,
                                    study_uid,
                                    series_uid,
                                });
                            }
                        });
                    }
                }

                // ── Referenced by ─────────────────────────────────────────
                if !r.to.is_empty() {
                    ui.label(RichText::new("↙ Referenced by:"));
                    for refr in &r.to {
                        let uid_tail = refr.from_sop_instance_uid
                            [refr.from_sop_instance_uid.len().saturating_sub(8)..]
                            .to_owned();
                        let modality = if refr.modality.is_empty() {
                            String::new()
                        } else {
                            format!(" [{}]", refr.modality)
                        };
                        let label = format!("{} <- …{}{}", refr.sequence_name, uid_tail, modality);
                        let color = if refr.available {
                            AVAILABLE_COLOR
                        } else {
                            MISSING_COLOR
                        };
                        let from_uid = refr.from_sop_instance_uid.clone();
                        // to_study/series_instance_uid are repurposed by references_to()
                        // to carry the study/series of the *from* instance via a JOIN.
                        let study_uid = refr.to_study_instance_uid.clone();
                        let series_uid = refr.to_series_instance_uid.clone();
                        let available = refr.available;
                        let hover = if available {
                            format!("{}\n{}", refr.from_sop_instance_uid, refr.to_sop_class_uid)
                        } else {
                            format!(
                                "{}\n{}\n(not available locally)",
                                refr.from_sop_instance_uid, refr.to_sop_class_uid
                            )
                        };
                        ui.indent(format!("reft{pi}{si}{ri}{ii}{uid_tail}"), |ui| {
                            let resp = ui
                                .add(
                                    egui::Label::new(RichText::new(label).color(color))
                                        .sense(Sense::click()),
                                )
                                .on_hover_text(hover);
                            if resp.double_clicked() && available {
                                actions.push(TreeAction::NavigateToSop {
                                    sop_uid: from_uid,
                                    study_uid,
                                    series_uid,
                                });
                            }
                        });
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patient_without_an_id_is_never_offered_a_reload() {
        // The query key would be meaningless, so the entry is disabled with the
        // reason in its hover text rather than silently doing nothing.
        let none = HashSet::new();
        assert!(reload_blocked("", false, &none).is_some());
        assert!(reload_blocked("   ", false, &none).is_some());
        assert!(reload_blocked("PAT001", false, &none).is_none());
    }

    #[test]
    fn a_reload_stands_down_for_the_top_level_query_and_for_itself() {
        let none = HashSet::new();
        assert!(reload_blocked("PAT001", true, &none).is_some());
        let busy: HashSet<String> = ["PAT001".to_owned()].into_iter().collect();
        assert!(reload_blocked("PAT001", false, &busy).is_some());
        assert!(reload_blocked("PAT002", false, &busy).is_none());
    }

    // -- Ctrl/Shift-click picks (plan-67 §7) ---------------------------------

    use crate::backend::{Instance, Series, Study};

    fn series(uid: &str, n: usize) -> Series {
        Series {
            series_instance_uid: uid.into(),
            series_number: String::new(),
            modality: "CT".into(),
            series_description: String::new(),
            series_date: String::new(),
            series_time: String::new(),
            instances: (0..n)
                .map(|k| Instance {
                    sop_instance_uid: format!("{uid}.{k}"),
                    sop_class_uid: String::new(),
                    instance_number: k.to_string(),
                    attributes: Vec::new(),
                })
                .collect(),
            attributes: Vec::new(),
            number_of_series_related_instances: Some(n),
            load_state: LoadState::Loaded,
        }
    }

    /// Patient `id` with one study `<id>S` holding series `<id>A` (5
    /// instances) and `<id>B` (3).
    fn patient(id: &str) -> Patient {
        Patient {
            patient_id: id.into(),
            patient_name: String::new(),
            birth_date: String::new(),
            sex: String::new(),
            studies: vec![Study {
                study_instance_uid: format!("{id}S"),
                study_date: String::new(),
                study_description: String::new(),
                accession_number: String::new(),
                series: vec![series(&format!("{id}A"), 5), series(&format!("{id}B"), 3)],
                attributes: Vec::new(),
                load_state: LoadState::Loaded,
            }],
            attributes: Vec::new(),
        }
    }

    const PLAIN: PickModifiers = PickModifiers {
        toggle: false,
        range: false,
    };
    const CTRL: PickModifiers = PickModifiers {
        toggle: true,
        range: false,
    };
    const SHIFT: PickModifiers = PickModifiers {
        toggle: false,
        range: true,
    };
    const CTRL_SHIFT: PickModifiers = PickModifiers {
        toggle: true,
        range: true,
    };

    fn picked(m: &MultiSelection, patients: &[Patient]) -> Vec<(usize, usize, usize)> {
        m.resolve(patients).map(|(_, p)| p).unwrap_or_default()
    }

    #[test]
    fn a_plain_click_picks_nothing_and_ctrl_keeps_the_clicked_one() {
        let p = vec![patient("P")];
        let mut m = MultiSelection::default();
        m.click(&p[0], 0, 0, 1, PLAIN);
        assert!(m.is_empty());
        // Click A, Ctrl-click B → both, as in a file manager.
        m.click(&p[0], 0, 1, 2, CTRL);
        assert_eq!(picked(&m, &p), [(0, 0, 1), (0, 1, 2)]);
        // Ctrl-click again → toggled off.
        m.click(&p[0], 0, 1, 2, CTRL);
        assert_eq!(picked(&m, &p), [(0, 0, 1)]);
        // A plain click drops the set.
        m.click(&p[0], 0, 1, 0, PLAIN);
        assert!(m.is_empty());
    }

    #[test]
    fn shift_picks_a_range_from_the_anchor_within_its_series() {
        let p = vec![patient("P")];
        let mut m = MultiSelection::default();
        m.click(&p[0], 0, 0, 3, PLAIN);
        m.click(&p[0], 0, 0, 1, SHIFT);
        assert_eq!(picked(&m, &p), [(0, 0, 1), (0, 0, 2), (0, 0, 3)]);
        // The anchor stays: a second Shift-click replaces the range.
        m.click(&p[0], 0, 0, 4, SHIFT);
        assert_eq!(picked(&m, &p), [(0, 0, 3), (0, 0, 4)]);
    }

    #[test]
    fn ctrl_shift_adds_a_range_to_the_set() {
        let p = vec![patient("P")];
        let mut m = MultiSelection::default();
        m.click(&p[0], 0, 1, 0, PLAIN);
        m.click(&p[0], 0, 1, 0, CTRL);
        m.click(&p[0], 0, 0, 0, CTRL);
        m.click(&p[0], 0, 0, 2, CTRL_SHIFT);
        assert_eq!(picked(&m, &p), [(0, 0, 0), (0, 0, 1), (0, 0, 2), (0, 1, 0)]);
    }

    /// A range never crosses series: with the anchor in another series,
    /// Shift picks only the clicked instance.
    #[test]
    fn shift_into_another_series_picks_only_the_clicked_one() {
        let p = vec![patient("P")];
        let mut m = MultiSelection::default();
        m.click(&p[0], 0, 0, 1, PLAIN);
        m.click(&p[0], 0, 1, 2, SHIFT);
        assert_eq!(picked(&m, &p), [(0, 1, 2)]);
    }

    #[test]
    fn a_pick_in_another_patient_starts_a_new_set() {
        let p = vec![patient("P"), patient("Q")];
        let mut m = MultiSelection::default();
        m.click(&p[0], 0, 0, 0, CTRL);
        m.click(&p[0], 0, 0, 1, CTRL);
        m.click(&p[1], 0, 0, 2, CTRL);
        assert_eq!(m.resolve(&p), Some((1, vec![(0, 0, 2)])));
    }

    /// Picks are UIDs: they follow their instances when positions shift, and
    /// a pick the tree no longer has is left out.
    #[test]
    fn picks_resolve_by_uid() {
        let mut p = vec![patient("P")];
        let mut m = MultiSelection::default();
        m.click(&p[0], 0, 1, 0, CTRL);
        m.click(&p[0], 0, 1, 2, CTRL);
        p[0].studies[0].series.remove(0);
        p[0].studies[0].series[0].instances.remove(0);
        assert_eq!(picked(&m, &p), [(0, 0, 1)]);
        p[0].studies.clear();
        assert_eq!(m.resolve(&p), None);
    }
}
