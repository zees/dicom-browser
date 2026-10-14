//! The Defacing section of the anonymize tab (plan-57 §4.4, §6).
//!
//! The tab is the hub: it owns the coverage table — one row per frame of
//! reference, plus the series that cannot be masked — and the specs the
//! operator authored in MPR viewers. Viewers send specs here; the tab copies
//! them and never reads a viewer live. Whatever reaches the worker is what the
//! operator confirmed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use egui::{Color32, RichText, Ui};

use crate::app::TabId;
use crate::app::deface_coverage::{
    Coverage, CoverageChoices, CoverageRow, HeaderScan, RowKind, RowStatus, ScanItem, compute,
};
use crate::dicomhelper::deident::strict::FaceRisk;
use crate::model::deface::{DefaceJob, DefaceSpec, FillPolicy, short_for_uid};
use crate::ui::scope_tree::ScopeTree;

use super::{HeaderScanRequest, OK_COLOR, TabRequest, WARN_COLOR};

enum ScanState {
    Idle,
    Running(Receiver<HeaderScan>),
    Done(HeaderScan),
}

/// Open a viewer on a series of a frame (plan-57 §6), optionally with a spec
/// loaded.
pub struct DefineRequest {
    pub study_uid: String,
    pub series_uid: String,
    /// Shown as the tab label until the viewer has its own.
    pub label: String,
    /// For a viewer opened on a series the browser tree has not loaded.
    pub modality: String,
    pub description: String,
    /// The spec to start from, in patient mm of that frame.
    pub spec: Option<DefaceSpec>,
    /// Turn the preview on straight away (a *Registered* row's check).
    pub preview: bool,
    /// Strict, and the frame has no Body Part Examined: the viewer offers
    /// *Confirm: no face* beside the defacing controls.
    pub confirm_no_face: bool,
}

pub(super) struct DefaceSection {
    scan: ScanState,
    /// The SOP UIDs the last scan was asked about.
    scanned: HashSet<String>,
    choices: CoverageChoices,
    /// Which viewer authored each frame, for *Show in viewer*.
    viewers: HashMap<String, TabId>,
    /// One-line notices per frame ("replaced the previous geometry").
    notices: HashMap<String, String>,
    fill_value: f64,
    status: Option<String>,
}

impl DefaceSection {
    pub fn new() -> Self {
        Self {
            scan: ScanState::Idle,
            scanned: HashSet::new(),
            choices: CoverageChoices::default(),
            viewers: HashMap::new(),
            notices: HashMap::new(),
            fill_value: -1000.0,
            status: None,
        }
    }

    /// A viewer sent a spec. Sending a second one for a frame replaces the
    /// first, with a notice.
    pub fn receive(&mut self, spec: DefaceSpec, viewer: TabId) {
        let for_uid = spec.frame_of_reference_uid.clone();
        let replaced = self.choices.author(spec);
        self.viewers.insert(for_uid.clone(), viewer);
        if replaced {
            self.notices
                .insert(for_uid, "replaced the previous geometry".to_owned());
        } else {
            self.notices.remove(&for_uid);
        }
    }

    pub fn scan_done(&self) -> bool {
        matches!(self.scan, ScanState::Done(_))
    }

    /// Follow the Strict preset: no *write unmasked* where a face may be, and
    /// none needed where none can be.
    pub fn set_strict(&mut self, strict: bool) {
        self.choices.strict = strict;
    }

    /// Strict, and nothing in the header says whether the frame shows a face:
    /// the operator may look in a viewer and confirm it does not. A series
    /// without plane geometry cannot be shown in one, so it never qualifies.
    fn confirmable(&self, row: &CoverageRow) -> bool {
        self.choices.strict
            && row.face == FaceRisk::Unknown
            && matches!(row.kind, RowKind::Frame(_))
            && row.representative().is_some()
    }

    /// A viewer confirmed that frame `for_uid` shows no face (Strict). It
    /// counts only for a frame whose images have no Body Part Examined;
    /// [`compute`] ignores it anywhere else.
    pub fn confirm_no_face(&mut self, for_uid: String, viewer: TabId) {
        self.viewers.insert(for_uid.clone(), viewer);
        self.notices
            .insert(for_uid.clone(), "confirmed in the viewer".to_owned());
        self.choices.no_face_fors.insert(for_uid);
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let ScanState::Running(rx) = &self.scan {
            match rx.try_recv() {
                Ok(scan) => self.scan = ScanState::Done(scan),
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint(),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.status = Some("the header pass stopped".to_owned());
                    self.scan = ScanState::Idle;
                }
            }
        }
    }

    /// The table for the current selection, or `None` before the header pass.
    pub fn coverage(&self, tree: &ScopeTree) -> Option<Coverage> {
        let ScanState::Done(scan) = &self.scan else {
            return None;
        };
        Some(compute(scan, &selected(tree), &self.choices))
    }

    /// The job to run, when the table has no open row.
    pub fn job(&self, tree: &ScopeTree) -> Option<DefaceJob> {
        self.coverage(tree)
            .filter(|c| c.unresolved == 0)
            .map(|c| c.job)
    }

    /// Why the run cannot start yet, if defacing is the reason.
    pub fn blocked_reason(&self, tree: &ScopeTree) -> Option<String> {
        if !self.scan_done() || self.needs_rescan(tree) {
            return Some("Wait for the defacing header pass.".to_owned());
        }
        let coverage = self.coverage(tree)?;
        let choices = if self.choices.strict {
            "define the geometry or leave them out (Strict does not write a face unmasked)"
        } else {
            "define the geometry, leave them out, or write them unmasked"
        };
        (coverage.unresolved > 0).then(|| {
            format!(
                "{} object(s) that may show the face are not covered — {choices}.",
                coverage.unresolved
            )
        })
    }

    /// Objects the confirmation must name: those written unmasked.
    pub fn unmasked_summary(&self, tree: &ScopeTree) -> Vec<String> {
        let Some(coverage) = self.coverage(tree) else {
            return Vec::new();
        };
        coverage
            .rows
            .iter()
            .filter(|r| r.status == RowStatus::WriteUnmasked)
            .map(|r| {
                let objects: Vec<String> = r.objects.iter().map(|s| s.label()).collect();
                format!("{} — {}", row_title(r), objects.join(", "))
            })
            .collect()
    }

    fn needs_rescan(&self, tree: &ScopeTree) -> bool {
        let mut missing = false;
        tree.for_each_selected(|s| missing |= !self.scanned.contains(s.sop_uid));
        missing
    }

    /// Render the section. `replace` hides *Leave out*, which would prune a
    /// *replace the originals* scope.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        tree: &mut ScopeTree,
        temp_guard: &Arc<crate::app::TempDirGuard>,
        replace: bool,
        retain_uids: bool,
        open_tabs: &HashSet<TabId>,
    ) -> (Option<TabRequest>, bool) {
        self.poll(ui.ctx());
        let mut request = None;
        let mut remove = false;

        // The header pass runs once the scope is retrieved, and again if the
        // selection gains an instance it has not seen.
        let idle =
            matches!(self.scan, ScanState::Idle) || (self.scan_done() && self.needs_rescan(tree));
        if idle && tree.retrieve_done() {
            let mut items = Vec::new();
            tree.for_each_selected(|s| {
                items.push(ScanItem {
                    sop_uid: s.sop_uid.to_owned(),
                    study_uid: s.study_uid.to_owned(),
                    series_uid: s.series_uid.to_owned(),
                    modality: s.modality.to_owned(),
                    series_description: s.series_description.to_owned(),
                    path: s.path.to_owned(),
                });
            });
            self.scanned = items.iter().map(|i| i.sop_uid.clone()).collect();
            let (tx, rx) = std::sync::mpsc::channel();
            self.scan = ScanState::Running(rx);
            request = Some(TabRequest::HeaderScan(HeaderScanRequest {
                items,
                tx,
                temp_guard: Arc::clone(temp_guard),
            }));
        }

        ui.horizontal(|ui| {
            ui.label(RichText::new("Defacing").strong());
            ui.label("Fill:");
            let mut air = matches!(self.choices.fill, FillPolicy::Air);
            if ui
                .radio(air, "air")
                .on_hover_text(
                    "CT: −1000 HU. Others: the pixel padding value if the image has \
                     one, else no signal.",
                )
                .clicked()
            {
                air = true;
                self.choices.fill = FillPolicy::Air;
            }
            if ui.radio(!air, "value").clicked() {
                self.choices.fill = FillPolicy::Value(self.fill_value);
            }
            if !matches!(self.choices.fill, FillPolicy::Air)
                && ui
                    .add(
                        egui::DragValue::new(&mut self.fill_value)
                            .speed(1.0)
                            .suffix(" (HU for CT)"),
                    )
                    .changed()
            {
                self.choices.fill = FillPolicy::Value(self.fill_value);
            }
            ui.separator();
            if !self.choices.strict && ui.button("Remove defacing").clicked() {
                remove = true;
            }
            if cfg!(debug_assertions)
                && ui
                    .button("Load spec (JSON)…")
                    .on_hover_text("Debug builds: load a DefaceSpec written as JSON.")
                    .clicked()
            {
                self.load_json();
            }
        });
        ui.label(
            RichText::new(
                "A cut plane removes the front of the head and a block covers the \
                 teeth, in every image of a frame of reference and in its RTSTRUCT \
                 contours and SEG frames. Ears and other features are not covered: \
                 whether the face is gone is your judgement of the 3-D preview.",
            )
            .weak()
            .small(),
        );
        if retain_uids {
            ui.label(
                RichText::new(
                    "⚠ Defacing changes pixel data and contours, which needs new UIDs: \
                     choose \"Replace consistently\" above.",
                )
                .color(Color32::RED),
            );
        }
        if let Some(status) = &self.status {
            ui.label(RichText::new(status).weak());
        }

        match &self.scan {
            ScanState::Idle if !tree.retrieve_done() => {
                ui.weak("The coverage table appears once every instance is retrieved.");
            }
            ScanState::Idle | ScanState::Running(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading headers…");
                });
            }
            ScanState::Done(scan) => {
                if !scan.errors.is_empty() {
                    ui.label(
                        RichText::new(format!(
                            "⚠ {} instance(s) could not be read and block the run.",
                            scan.errors.len()
                        ))
                        .color(WARN_COLOR),
                    )
                    .on_hover_text(
                        scan.errors
                            .iter()
                            .map(|(sop, e)| format!("{sop}: {e}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    );
                }
            }
        }

        if let Some(coverage) = self.coverage(tree) {
            let action = self.show_table(ui, &coverage, replace, open_tabs);
            match action {
                Some(RowAction::Define(r)) => request = Some(TabRequest::DefineInViewer(*r)),
                Some(RowAction::Show(id)) => request = Some(TabRequest::ShowViewer(id)),
                Some(RowAction::LeaveOut(series)) => {
                    for uid in series {
                        tree.set_series_checked(&uid, false);
                    }
                }
                Some(RowAction::UnmaskFor(f)) => {
                    self.choices.unmasked_fors.insert(f);
                }
                Some(RowAction::UnmaskSeries(s)) => {
                    self.choices.unmasked_series.insert(s);
                }
                Some(RowAction::Undo(kind)) => match kind {
                    RowKind::Frame(f) => {
                        self.choices.unmasked_fors.remove(&f);
                        self.choices.no_face_fors.remove(&f);
                    }
                    RowKind::NoGeometry { series_uid, .. } => {
                        self.choices.unmasked_series.remove(&series_uid);
                    }
                    RowKind::Enhanced { .. } => {}
                },
                None => {}
            }
            if coverage.unresolved == 0 && !coverage.rows.is_empty() {
                ui.label(RichText::new("✔ Every object is covered.").color(OK_COLOR));
            }
        }
        (request, remove)
    }

    fn show_table(
        &self,
        ui: &mut Ui,
        coverage: &Coverage,
        replace: bool,
        open_tabs: &HashSet<TabId>,
    ) -> Option<RowAction> {
        let mut action = None;
        if coverage.rows.is_empty() {
            ui.weak("No object in the selection can show the face.");
            return None;
        }
        egui::Grid::new("anon_deface_coverage")
            .num_columns(4)
            .spacing([10.0, 4.0])
            .striped(true)
            .show(ui, |ui| {
                for header in ["Frame of reference", "Objects", "Coverage", ""] {
                    ui.label(RichText::new(header).small().strong());
                }
                ui.end_row();
                for (i, row) in coverage.rows.iter().enumerate() {
                    ui.label(RichText::new(row_title(row)).monospace())
                        .on_hover_text(match &row.kind {
                            RowKind::Frame(f) => f.clone(),
                            RowKind::NoGeometry { reason, .. } => reason.clone(),
                            RowKind::Enhanced { .. } => {
                                "enhanced multi-frame: geometry lives in per-frame \
                                 functional groups, which defacing does not read"
                                    .to_owned()
                            }
                        });
                    // Labels do not wrap: a grid column wraps to whatever is
                    // left over and would break a series name per word.
                    ui.vertical(|ui| {
                        for s in &row.objects {
                            ui.add(egui::Label::new(s.label()).extend());
                        }
                    });
                    ui.vertical(|ui| {
                        let (text, color, hover) = status_text(&row.status);
                        ui.add(egui::Label::new(RichText::new(text).color(color)).extend())
                            .on_hover_text(hover);
                        if let RowKind::Frame(f) = &row.kind
                            && let Some(n) = self.notices.get(f)
                        {
                            ui.label(RichText::new(n).weak().small());
                        }
                    });
                    // One button per line, all as wide as the column.
                    ui.vertical(|ui| {
                        ui.set_width(150.0);
                        ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                            if let Some(a) =
                                self.row_buttons(ui, i, row, &coverage.job, replace, open_tabs)
                            {
                                action = Some(a);
                            }
                        });
                    });
                    ui.end_row();
                }
            });
        action
    }

    fn row_buttons(
        &self,
        ui: &mut Ui,
        i: usize,
        row: &CoverageRow,
        job: &DefaceJob,
        replace: bool,
        open_tabs: &HashSet<TabId>,
    ) -> Option<RowAction> {
        let mut action = None;
        // Only where nothing covers the frame yet: geometry already defined
        // or carried there takes precedence over a confirmation.
        let confirm_no_face =
            self.confirmable(row) && matches!(row.status, RowStatus::NotCovered(_));
        let define = |spec: Option<DefaceSpec>, preview: bool| {
            row.representative().map(|s| {
                RowAction::Define(Box::new(DefineRequest {
                    study_uid: s.study_uid.clone(),
                    series_uid: s.series_uid.clone(),
                    label: s.label(),
                    modality: s.modality.clone(),
                    description: s.description.clone(),
                    spec,
                    preview,
                    confirm_no_face,
                }))
            })
        };
        let viewable = row.representative().is_some();
        let no_viewer = "no image series of this frame can be shown in a viewer";
        ui.push_id(("deface_row", i), |ui| match (&row.kind, &row.status) {
            (RowKind::Frame(f), RowStatus::Authored) => {
                let viewer = self.viewers.get(f).copied();
                let open = viewer.is_some_and(|id| open_tabs.contains(&id));
                if ui
                    .add_enabled(open, egui::Button::new("Show in viewer"))
                    .on_disabled_hover_text("the viewer was closed")
                    .clicked()
                    && let Some(id) = viewer
                {
                    action = Some(RowAction::Show(id));
                }
                if !open
                    && ui
                        .add_enabled(viewable, egui::Button::new("Edit in viewer"))
                        .on_disabled_hover_text(no_viewer)
                        .clicked()
                {
                    action = define(self.choices.authored_spec(f).cloned(), true);
                }
            }
            (RowKind::Frame(f), RowStatus::Registered { .. }) => {
                let carried = job.get(f).and_then(|c| c.spec()).cloned();
                if ui
                    .add_enabled(viewable, egui::Button::new("Preview"))
                    .on_hover_text(
                        "Open a viewer on this frame with the carried geometry: \
                             your check of the registration.",
                    )
                    .on_disabled_hover_text(no_viewer)
                    .clicked()
                {
                    action = define(carried.clone(), true);
                }
                if ui
                    .add_enabled(viewable, egui::Button::new("Define here instead"))
                    .on_disabled_hover_text(no_viewer)
                    .clicked()
                {
                    action = define(carried, false);
                }
            }
            (RowKind::Frame(f), RowStatus::NotCovered(_)) => {
                if ui
                    .add_enabled(viewable, egui::Button::new("Define in viewer"))
                    .on_disabled_hover_text(no_viewer)
                    .clicked()
                {
                    action = define(None, false);
                }
                if !replace && ui.button("Leave out").clicked() {
                    action = Some(RowAction::LeaveOut(series_of(row)));
                }
                if !self.choices.strict
                    && ui
                        .button(RichText::new("Write unmasked").color(WARN_COLOR))
                        .clicked()
                {
                    action = Some(RowAction::UnmaskFor(f.clone()));
                }
                if self.confirmable(row) {
                    ui.label(
                        RichText::new("no Body Part Examined: check it in the viewer")
                            .small()
                            .weak(),
                    )
                    .on_hover_text(
                        "Strict cannot tell from the header whether these images show the \
                         face. Open them with Define in viewer: deface them there or, if no \
                         part of the face is in the images, confirm that in the viewer's \
                         defacing section.",
                    );
                }
            }
            (RowKind::NoGeometry { series_uid, .. }, RowStatus::CannotMask) => {
                if !replace && ui.button("Leave out").clicked() {
                    action = Some(RowAction::LeaveOut(series_of(row)));
                }
                if !self.choices.strict
                    && ui
                        .button(RichText::new("Write unmasked").color(WARN_COLOR))
                        .clicked()
                {
                    action = Some(RowAction::UnmaskSeries(series_uid.clone()));
                }
            }
            (RowKind::Enhanced { .. }, _) => {
                if replace {
                    ui.label(
                        RichText::new("choose another destination to leave it out")
                            .weak()
                            .small(),
                    );
                } else if ui.button("Leave out").clicked() {
                    action = Some(RowAction::LeaveOut(series_of(row)));
                }
            }
            (_, RowStatus::WriteUnmasked | RowStatus::NoFace { confirmed: true })
                if ui.button("Undo").clicked() =>
            {
                action = Some(RowAction::Undo(row.kind.clone()));
            }
            _ => {}
        });
        action
    }

    fn load_json(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Load defacing spec")
            .add_filter("JSON", &["json"])
            .pick_file()
        else {
            return;
        };
        let result = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| serde_json::from_str::<DefaceSpec>(&text).map_err(|e| e.to_string()));
        self.status = Some(match result {
            Ok(spec) => {
                let f = short_for_uid(&spec.frame_of_reference_uid);
                self.choices.author(spec);
                format!("Loaded the geometry for frame {f}.")
            }
            Err(e) => format!("Could not load {}: {e}", path.display()),
        });
    }
}

enum RowAction {
    Define(Box<DefineRequest>),
    Show(TabId),
    LeaveOut(Vec<String>),
    UnmaskFor(String),
    UnmaskSeries(String),
    Undo(RowKind),
}

fn selected(tree: &ScopeTree) -> HashSet<String> {
    let mut out = HashSet::new();
    tree.for_each_selected(|s| {
        out.insert(s.sop_uid.to_owned());
    });
    out
}

fn series_of(row: &CoverageRow) -> Vec<String> {
    row.objects.iter().map(|s| s.series_uid.clone()).collect()
}

fn row_title(row: &CoverageRow) -> String {
    match &row.kind {
        RowKind::Frame(f) => short_for_uid(f),
        RowKind::NoGeometry { .. } => "(no geometry)".to_owned(),
        RowKind::Enhanced { .. } => "(enhanced multi-frame)".to_owned(),
    }
}

/// Label, colour and an explanation for a row's coverage.
fn status_text(status: &RowStatus) -> (String, Color32, String) {
    const UNMASKED_CHOICES: &str = "Define the geometry in a viewer, leave its series out, or \
                                    write them unmasked.";
    match status {
        RowStatus::Authored => (
            "✔ defined".to_owned(),
            OK_COLOR,
            "A cut plane and/or block was positioned in a viewer for this frame of \
             reference. Every image in it is masked, and its RTSTRUCT contours and SEG \
             masks are cut."
                .to_owned(),
        ),
        RowStatus::Registered { via_regs, .. } => (
            format!(
                "✔ via REG {}",
                via_regs
                    .iter()
                    .map(|r| short_for_uid(r))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            OK_COLOR,
            "The geometry of a defined frame is carried here over a rigid spatial \
             registration in the scope. Preview it to check the registration."
                .to_owned(),
        ),
        RowStatus::WriteUnmasked => (
            "⚠ written unmasked".to_owned(),
            WARN_COLOR,
            "You chose to write these objects without defacing. They carry no defacing \
             claim. Undo to decide otherwise."
                .to_owned(),
        ),
        RowStatus::NoFace { confirmed: false } => (
            "✔ no face — not defaced".to_owned(),
            OK_COLOR,
            "Strict: none of these images is a CT, MR or PET of the head or neck \
             (Body Part Examined names another region), so there is no face to remove. \
             They are written without defacing and carry no defacing claim."
                .to_owned(),
        ),
        RowStatus::NoFace { confirmed: true } => (
            "✔ no face — confirmed by you".to_owned(),
            WARN_COLOR,
            "Strict: these images have no Body Part Examined. You confirmed that they \
             show no face, so they are written without defacing and carry no defacing \
             claim. The run report records your confirmation. Undo to decide otherwise."
                .to_owned(),
        ),
        RowStatus::NotCovered(why) => (
            "✖ no geometry yet".to_owned(),
            Color32::RED,
            format!(
                "Nothing removes the face here yet: no cut plane or block was positioned \
                 for this frame of reference, and {why}. As it stands, its images would \
                 show the face, so the run is blocked. {UNMASKED_CHOICES}"
            ),
        ),
        RowStatus::CannotMask => (
            "✖ cannot be masked".to_owned(),
            Color32::RED,
            "These images have no plane geometry (or are colour), so no cut plane can \
             be placed on them. Leave them out or write them unmasked."
                .to_owned(),
        ),
        RowStatus::Enhanced => (
            "✖ not supported".to_owned(),
            Color32::RED,
            "Enhanced multi-frame image: its geometry lives in per-frame functional \
             groups, which defacing does not read. It would fail, so leave it out."
                .to_owned(),
        ),
    }
}
