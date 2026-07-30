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

#[derive(Default, Clone)]
pub struct SearchMarks {
    pub active: bool,
    pub patients: HashSet<usize>,
    pub studies: HashSet<(usize, usize)>,
    pub series: HashSet<(usize, usize, usize)>,
    pub instances: HashSet<(usize, usize, usize, usize)>,
}

impl SearchMarks {
    pub fn clear(&mut self) {
        self.active = false;
        self.patients.clear();
        self.studies.clear();
        self.series.clear();
        self.instances.clear();
    }
}

// ---------------------------------------------------------------------------
// Tree actions (signalled back to the caller for lazy loading)
// ---------------------------------------------------------------------------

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
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
    },
    /// User clicked "View" on a bundle whose primary component is an RT Plan.
    ViewRtPlan {
        pi: usize,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        rtstruct_study_uid: Option<String>,
        rtstruct_series_uid: Option<String>,
        rtstruct_sop_uid: Option<String>,
        rtstruct_sop_class_uid: Option<String>,
    },
    /// User clicked "View" on a bundle whose primary component is an RT Dose.
    ViewRtDose {
        pi: usize,
        /// Anchor RT Dose instance UIDs (bundle lookup + tab identity). This is
        /// the first dose of `initial_dose_sop_uids`, or the bundle's first
        /// dose when that list is empty.
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        /// SOP UIDs of the doses to load initially (single dose, or an
        /// auto-summable set of disjoint PLAN tiles). Empty when the bundle's
        /// PLAN doses overlap — then nothing is loaded and the dose selection
        /// dialog opens for the user to decide.
        initial_dose_sop_uids: Vec<String>,
        /// Referenced RT Plan (from the same bundle), if present.
        rtplan_study_uid: Option<String>,
        rtplan_series_uid: Option<String>,
        rtplan_sop_uid: Option<String>,
        rtplan_sop_class_uid: Option<String>,
        /// Referenced RT Structure Set (from the same bundle), if present.
        rtstruct_study_uid: Option<String>,
        rtstruct_series_uid: Option<String>,
        rtstruct_sop_uid: Option<String>,
        rtstruct_sop_class_uid: Option<String>,
    },
    /// User selected "View DICOM attributes" on an instance – always opens the
    /// raw attribute tree, regardless of modality (e.g. for SR instances).
    ViewInstanceAttributes(usize, usize, usize, usize),
    /// User clicked "Open" on an RT Bundle item – open the raw AttributeEditor
    /// for that SOP instance, addressed by UIDs rather than tree indices
    /// (the instance may not be present in the in-memory patient tree).
    OpenInstanceAttributesByUid {
        pi: usize,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        /// Modality string used to label the new tab (e.g. "RTPLAN").
        modality: String,
    },
    /// User selected "View RT Data" on a Patient or Study node.
    /// `si` is `None` for patient scope, `Some(si)` for a single study.
    ViewRtData { pi: usize, si: Option<usize> },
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
    /// User chose "Extract Data…" on a study node.
    ExtractDataStudy { pi: usize, si: usize },
    /// User chose "Extract Data…" on a series node.
    ExtractDataSeries { pi: usize, si: usize, ri: usize },
    /// User chose "Create Zip file…" on any hierarchy level.
    /// `si`/`ri`/`ii` are `None` for levels above the chosen scope.
    CreateZip {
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
fn format_person_name(raw: &str) -> String {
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
        SeriesViewer::ImageStack | SeriesViewer::Segmentation => {
            let label = if viewer == SeriesViewer::Segmentation {
                "View Segmentation"
            } else {
                "View Series"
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
            series_instance_entry(ui, actions, series, "View Dose", |ii| TreeAction::ViewDose {
                pi,
                si,
                ri,
                ii,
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
// Rendering
// ---------------------------------------------------------------------------

/// Returns the list of actions the caller should handle (lazy loads + instance activation).
#[allow(clippy::too_many_arguments)]
pub fn show_tree(
    ui: &mut Ui,
    patients: &[Patient],
    state: &mut TreeViewState,
    selection: &mut TreeSelection,
    open_attribute_files: &[(String, String)],
    search_marks: &SearchMarks,
    instance_refs: &HashMap<String, InstanceReferences>,
    has_ref_backend: bool,
    has_delete_backend: bool,
    has_fhir_backend: bool,
) -> Vec<TreeAction> {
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

    egui::ScrollArea::vertical()
        .id_salt("tree_scroll")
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
                    }
                    if search_marks.active && search_marks.patients.contains(&pi) {
                        ui.label(RichText::new("●").color(SEARCH_HIT_COLOR).small());
                    }
                    let resp = ui.selectable_label(patient_selected, &patient_label);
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
                    }
                    if resp.double_clicked() {
                        state.patients_open[pi] = !state.patients_open[pi];
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Search…").clicked() {
                            actions.push(TreeAction::OpenSearch {
                                pi,
                                si: None,
                                ri: None,
                                ii: None,
                            });
                            ui.close();
                        }
                        if ui.button("View RT Data").clicked() {
                            actions.push(TreeAction::ViewRtData { pi, si: None });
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
                        if ui.button("Create Zip file…").clicked() {
                            actions.push(TreeAction::CreateZip {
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
                            let resp = ui.selectable_label(study_selected, &study_label);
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
                            }
                            resp.context_menu(|ui| {
                                if ui.button("Search…").clicked() {
                                    actions.push(TreeAction::OpenSearch {
                                        pi,
                                        si: Some(si),
                                        ri: None,
                                        ii: None,
                                    });
                                    ui.close();
                                }
                                if ui.button("View RT Data").clicked() {
                                    actions.push(TreeAction::ViewRtData { pi, si: Some(si) });
                                    ui.close();
                                }
                                if has_fhir_backend {
                                    if ui.button("View ImagingStudy").clicked() {
                                        actions.push(TreeAction::ViewImagingStudy { pi, si });
                                        ui.close();
                                    }
                                    if ui.button("Create Notification").clicked() {
                                        actions.push(TreeAction::CreateNotification {
                                            pi,
                                            si: Some(si),
                                        });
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
                                    let resp = ui.selectable_label(ser_selected, &series_label);
                                    if ser_selected && state.scroll_to_selection != PendingScroll::None {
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
                                    }
                                    resp.context_menu(|ui| {
                                        series_view_entries(
                                            ui,
                                            &mut actions,
                                            pi,
                                            si,
                                            ri,
                                            series,
                                        );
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
                                            actions.push(TreeAction::ExtractDataSeries {
                                                pi,
                                                si,
                                                ri,
                                            });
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

                                    let sop_uid = instance.sop_instance_uid.clone();
                                    let refs = instance_refs.get(&sop_uid);
                                    let key = (pi, si, ri, ii);
                                    let inst_open = has_ref_backend
                                        && *state.refs_open.get(&key).unwrap_or(&false);

                                    ui.indent(format!("ser{pi}{si}{ri}inst{ii}"), |ui| {
                                        let resp = ui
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
                                                ui.selectable_label(inst_selected, &inst_label)
                                            })
                                            .inner;
                                        if inst_selected && state.scroll_to_selection != PendingScroll::None {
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
                                        resp.context_menu(|ui| {
                                            // "View Registration" only for Spatial Registration Storage.
                                            let sop_class = &instance.sop_class_uid;
                                            if sop_class == "1.2.840.10008.5.1.4.1.1.66.1" {
                                                if ui.button("View Registration").clicked() {
                                                    actions.push(TreeAction::ViewRegistration(
                                                        pi, si, ri, ii,
                                                    ));
                                                    ui.close();
                                                }
                                                ui.separator();
                                            }
                                            if crate::backend::is_rtstruct(&series.modality) {
                                                if ui.button("View RT Structure Set").clicked() {
                                                    actions.push(TreeAction::ViewRtStructureSet(
                                                        pi, si, ri, ii,
                                                    ));
                                                    ui.close();
                                                }
                                                ui.separator();
                                            }
                                            if crate::backend::is_segmentation(&series.modality) {
                                                if ui.button("View Segmentation").clicked() {
                                                    actions.push(TreeAction::ViewSegmentation(
                                                        pi, si, ri, ii,
                                                    ));
                                                    ui.close();
                                                }
                                                ui.separator();
                                            }
                                            if crate::backend::is_rtplan(&series.modality) {
                                                if ui.button("View MLC Leaves").clicked() {
                                                    actions.push(TreeAction::ViewMlcLeaves {
                                                        pi,
                                                        si,
                                                        ri,
                                                        ii,
                                                    });
                                                    ui.close();
                                                }
                                                if ui.button("View Dose References").clicked() {
                                                    actions.push(TreeAction::ViewDoseReferences {
                                                        pi,
                                                        si,
                                                        ri,
                                                        ii,
                                                    });
                                                    ui.close();
                                                }
                                                ui.separator();
                                            }
                                            if crate::backend::is_rtdose(&series.modality) {
                                                if ui.button("View Dose").clicked() {
                                                    actions.push(TreeAction::ViewDose {
                                                        pi,
                                                        si,
                                                        ri,
                                                        ii,
                                                    });
                                                    ui.close();
                                                }
                                                ui.separator();
                                            }
                                            // "View" on a Key Object Selection: composite its
                                            // referenced content into an MPR viewer tab.
                                            if crate::backend::is_kos(&series.modality) {
                                                if ui.button("View").clicked() {
                                                    actions.push(
                                                        TreeAction::ViewKeyObjectSelection {
                                                            pi,
                                                            si,
                                                            ri,
                                                            ii,
                                                        },
                                                    );
                                                    ui.close();
                                                }
                                                ui.separator();
                                            }
                                            // "View DICOM attributes" for SR instances so the raw
                                            // attribute tree is still accessible.
                                            if crate::backend::is_structured_report(
                                                &series.modality,
                                            ) {
                                                if ui.button("View DICOM attributes").clicked() {
                                                    actions.push(
                                                        TreeAction::ViewInstanceAttributes(
                                                            pi, si, ri, ii,
                                                        ),
                                                    );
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
                                            if ui.button("Trans-Move…").clicked() {
                                                actions.push(TreeAction::OpenTransMove {
                                                    pi,
                                                    si: Some(si),
                                                    ri: Some(ri),
                                                    ii: Some(ii),
                                                });
                                                ui.close();
                                            }
                                            ui.separator();
                                            if ui.button("Set as Diff File A").clicked() {
                                                actions.push(TreeAction::SelectDiffBase(
                                                    pi, si, ri, ii,
                                                ));
                                                ui.close();
                                            }
                                            if ui.button("Compare with Diff File A").clicked() {
                                                actions.push(TreeAction::CompareWithDiffBase(
                                                    pi, si, ri, ii,
                                                ));
                                                ui.close();
                                            }
                                            if !open_attribute_files.is_empty() {
                                                ui.separator();
                                                ui.menu_button("Diff against open file", |ui| {
                                                    for (open_uid, open_label) in
                                                        open_attribute_files
                                                    {
                                                        if ui.button(open_label).clicked() {
                                                            actions.push(
                                                                TreeAction::CompareWithOpenFile(
                                                                    pi,
                                                                    si,
                                                                    ri,
                                                                    ii,
                                                                    open_uid.clone(),
                                                                ),
                                                            );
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
                                            if has_ref_backend
                                                && ui.button("Create FileLocator").clicked()
                                            {
                                                actions.push(TreeAction::CreateFileLocator {
                                                    pi,
                                                    si,
                                                    ri,
                                                    ii,
                                                });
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
                                                // Delete tree needs the local
                                                // reference index (filesystem only).
                                                if has_ref_backend
                                                    && ui.button("Delete tree").clicked()
                                                {
                                                    actions.push(TreeAction::DeleteTree {
                                                        pi,
                                                        si,
                                                        ri,
                                                        ii,
                                                    });
                                                    ui.close();
                                                }
                                            }
                                        });
                                        if resp.clicked() {
                                            *selection = TreeSelection {
                                                patient_idx: Some(pi),
                                                study_idx: Some(si),
                                                series_idx: Some(ri),
                                                instance_idx: Some(ii),
                                            };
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
