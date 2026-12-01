//! *File → Open MetaImage Folder…*: the `.mha` / `.mhd` files of a folder,
//! listed from their headers, each opened into an MPR tab on request
//! (plan-79 §5.2), or converted to DICOM (§7.3). Pure view: returns actions,
//! the app applies them.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use egui::{Color32, RichText};
use egui_extras::{Column, TableBuilder};

use super::export_job::{DestinationKind, ExportDestination, ExportEvent};
use crate::dicomhelper::metaimage_manifest::{MANIFEST_FILE, Manifest};
use crate::model::metaimage::{MetaImageHeader, ModalityChoice};

/// A conversion job, handed to the app (which owns the connections).
pub struct ConvertRequest {
    /// The files, each with the modality to write it as.
    pub files: Vec<(PathBuf, ModalityChoice)>,
    /// The listed folder: one study spans it unless `study_per_file`.
    pub folder: PathBuf,
    /// The patient of files the manifest does not list (all, without one).
    pub patient_id: String,
    pub patient_name: String,
    pub study_per_file: bool,
    /// The folder's manifest (valid; an invalid one blocks the conversion).
    pub manifest: Option<Arc<Manifest>>,
    pub destination: ExportDestination,
    /// Progress back to this tab.
    pub reply: mpsc::Sender<ExportEvent>,
    /// Set when the tab closes or the user cancels.
    pub cancel: Arc<AtomicBool>,
}

enum ConvertState {
    Idle,
    Running { label: String, fraction: f32 },
    Done(String),
    Failed(String),
}

/// The *Convert to DICOM* form and its job.
struct ConvertForm {
    open: bool,
    patient_id: String,
    patient_name: String,
    study_per_file: bool,
    destination: DestinationKind,
    state: ConvertState,
    notices: Vec<String>,
    rx: Option<mpsc::Receiver<ExportEvent>>,
    cancel: Arc<AtomicBool>,
}

/// One file of the folder, as its header read.
pub struct MetaImageEntry {
    pub path: PathBuf,
    pub name: String,
    pub file_bytes: u64,
    pub header: Result<MetaImageHeader, String>,
}

/// A folder as read: its files and its manifest (`None`: it has none; an
/// error list: it has one that is not valid).
pub struct MetaImageListing {
    pub entries: Vec<MetaImageEntry>,
    pub manifest: Option<Result<Manifest, Vec<String>>>,
}

/// The listed folder's manifest.
enum ManifestState {
    None,
    Valid(Arc<Manifest>),
    Invalid(Vec<String>),
}

/// What the user asked the tab for.
pub enum MetaImageListAction {
    /// Open these files, each as the modality given.
    Open(Vec<(PathBuf, ModalityChoice)>),
    /// List the folder again.
    Refresh,
    /// Convert files to DICOM.
    Convert(ConvertRequest),
}

pub struct MetaImageListTab {
    pub folder: PathBuf,
    entries: Vec<MetaImageEntry>,
    /// Per entry, by index.
    modality: Vec<ModalityChoice>,
    selected: BTreeSet<usize>,
    filter: String,
    /// The listing in flight, if any.
    listing: Option<mpsc::Receiver<MetaImageListing>>,
    manifest: ManifestState,
    /// A file to select once the listing is in (*Convert to DICOM…* from a
    /// MetaImage viewer tab).
    select_when_listed: Option<PathBuf>,
    convert: ConvertForm,
}

impl Drop for MetaImageListTab {
    fn drop(&mut self) {
        // Closing the tab stops a running conversion.
        self.convert.cancel.store(true, Ordering::Relaxed);
    }
}

impl MetaImageListTab {
    /// `patient`: the placeholder `(id, name)` the folder's viewer tabs show,
    /// the conversion's default identity.
    pub fn new(
        folder: PathBuf,
        listing: mpsc::Receiver<MetaImageListing>,
        patient: (String, String),
    ) -> Self {
        Self {
            folder,
            entries: Vec::new(),
            modality: Vec::new(),
            selected: BTreeSet::new(),
            filter: String::new(),
            listing: Some(listing),
            manifest: ManifestState::None,
            select_when_listed: None,
            convert: ConvertForm {
                open: false,
                patient_id: patient.0,
                patient_name: patient.1,
                study_per_file: false,
                destination: DestinationKind::Folder,
                state: ConvertState::Idle,
                notices: Vec::new(),
                rx: None,
                cancel: Arc::new(AtomicBool::new(false)),
            },
        }
    }

    /// A new listing replaces the shown one (*Refresh*).
    pub fn set_listing(&mut self, listing: mpsc::Receiver<MetaImageListing>) {
        self.listing = Some(listing);
    }

    /// Reading headers or converting.
    pub fn busy(&self) -> bool {
        self.listing.is_some() || self.converting()
    }

    fn converting(&self) -> bool {
        self.convert.rx.is_some()
    }

    pub fn context_label(&self) -> String {
        format!("MetaImage files in {}", self.folder.display())
    }

    /// Select `path` (now, or once listed) and open the conversion form.
    pub fn prepare_convert(&mut self, path: PathBuf) {
        self.convert.open = true;
        match self.entries.iter().position(|e| e.path == path) {
            Some(i) if self.listing.is_none() => {
                self.selected.clear();
                self.selected.insert(i);
            }
            _ => self.select_when_listed = Some(path),
        }
    }

    fn poll(&mut self) {
        self.poll_convert();
        let Some(rx) = &self.listing else {
            return;
        };
        match rx.try_recv() {
            Ok(MetaImageListing { entries, manifest }) => {
                self.manifest = match manifest {
                    None => ManifestState::None,
                    Some(Ok(m)) => ManifestState::Valid(Arc::new(m)),
                    Some(Err(errors)) => ManifestState::Invalid(errors),
                };
                // Keep the choices made for files that are still there; a
                // modality the manifest gives wins.
                let old: Vec<(PathBuf, ModalityChoice)> = self
                    .entries
                    .iter()
                    .map(|e| e.path.clone())
                    .zip(self.modality.iter().copied())
                    .collect();
                self.modality = entries
                    .iter()
                    .map(|e| {
                        self.manifest_modality(&e.name).unwrap_or_else(|| {
                            old.iter()
                                .find(|(p, _)| *p == e.path)
                                .map_or(ModalityChoice::Auto, |(_, m)| *m)
                        })
                    })
                    .collect();
                self.entries = entries;
                self.selected.clear();
                if let Some(path) = self.select_when_listed.take()
                    && let Some(i) = self.entries.iter().position(|e| e.path == path)
                {
                    self.selected.insert(i);
                }
                self.listing = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => self.listing = None,
        }
    }

    /// The valid manifest, if the folder has one.
    fn valid_manifest(&self) -> Option<&Arc<Manifest>> {
        match &self.manifest {
            ManifestState::Valid(m) => Some(m),
            _ => None,
        }
    }

    fn manifest_modality(&self, file_name: &str) -> Option<ModalityChoice> {
        self.valid_manifest()?.entry(file_name)?.series.modality
    }

    /// One line about the folder's manifest, and its errors if it has any.
    fn show_manifest(&self, ui: &mut egui::Ui) {
        let path = self.folder.join(MANIFEST_FILE);
        match &self.manifest {
            ManifestState::None => {}
            ManifestState::Valid(m) => {
                let listed = self
                    .entries
                    .iter()
                    .filter(|e| m.entry(&e.name).is_some())
                    .count();
                let r = ui.label(
                    RichText::new(format!(
                        "Manifest: {} patient(s), {} of the {} file(s) here",
                        m.patients.len(),
                        listed,
                        self.entries.len()
                    ))
                    .color(ui.visuals().hyperlink_color),
                );
                r.on_hover_text(match &m.source {
                    Some(source) => format!("{}\n\n{source}", path.display()),
                    None => path.display().to_string(),
                });
                if !m.warnings.is_empty() {
                    // Listed files not here (a cohort in parts) and label maps
                    // that don't exist: shown, but they don't stop it.
                    const SHOWN: usize = 25;
                    let mut tip: Vec<&str> =
                        m.warnings.iter().take(SHOWN).map(String::as_str).collect();
                    let more = format!("… and {} more", m.warnings.len().saturating_sub(SHOWN));
                    if m.warnings.len() > SHOWN {
                        tip.push(&more);
                    }
                    let text = if m.missing.is_empty() {
                        format!(
                            "⚠ {} label map(s) of the manifest don't exist",
                            m.warnings.len()
                        )
                    } else {
                        format!(
                            "⚠ {} file(s) the manifest lists are not in this folder",
                            m.missing.len()
                        )
                    };
                    ui.label(RichText::new(text).color(ui.visuals().warn_fg_color))
                        .on_hover_text(tip.join("\n"));
                }
            }
            ManifestState::Invalid(errors) => {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "⚠ {MANIFEST_FILE} has {} error(s); it is not used, and \
                             conversion is off until it is fixed or removed.",
                            errors.len()
                        ))
                        .color(ui.visuals().error_fg_color),
                    )
                    .on_hover_text(path.display().to_string());
                    if ui
                        .small_button("Copy errors")
                        .on_hover_text("To hand them to whoever (or whatever) wrote the manifest")
                        .clicked()
                    {
                        ui.ctx().copy_text(errors.join("\n"));
                    }
                });
                egui::CollapsingHeader::new("Errors")
                    .id_salt("metaimage_manifest_errors")
                    .default_open(errors.len() <= 5)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("metaimage_manifest_errors_scroll")
                            .max_height(160.0)
                            .show(ui, |ui| {
                                for e in errors {
                                    ui.label(RichText::new(e).monospace().small());
                                }
                            });
                    });
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<MetaImageListAction> {
        self.poll();
        let mut action = None;

        ui.horizontal(|ui| {
            ui.strong(self.folder.display().to_string());
            if self.listing.is_some() {
                ui.add(egui::Spinner::new());
                ui.label("Reading headers…");
                ui.ctx().request_repaint();
            }
        });
        ui.horizontal(|ui| {
            let readable: Vec<usize> = self
                .visible()
                .filter(|&i| self.entries[i].header.is_ok())
                .collect();
            if ui
                .add_enabled(
                    !self.selected.is_empty(),
                    egui::Button::new(format!("Open selected ({})", self.selected.len())),
                )
                .clicked()
            {
                action = Some(self.open(self.selected.iter().copied()));
            }
            if ui
                .add_enabled(!readable.is_empty(), egui::Button::new("Select all"))
                .clicked()
            {
                self.selected.extend(readable);
            }
            if ui
                .add_enabled(!self.selected.is_empty(), egui::Button::new("Select none"))
                .clicked()
            {
                self.selected.clear();
            }
            if ui
                .add_enabled(!self.busy(), egui::Button::new("Refresh"))
                .clicked()
            {
                action = Some(MetaImageListAction::Refresh);
            }
            ui.separator();
            if ui
                .selectable_label(self.convert.open, "Convert to DICOM…")
                .on_hover_text(
                    "Write the selected files as DICOM CT or MR series (the \
                     Modality column), to a folder, a zip or the active connection.",
                )
                .clicked()
            {
                self.convert.open = !self.convert.open;
            }
            ui.separator();
            ui.label("Filter:");
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(160.0));
        });
        self.show_manifest(ui);
        if self.convert.open
            && let Some(request) = self.show_convert(ui)
        {
            action = Some(MetaImageListAction::Convert(request));
        }
        ui.separator();

        if self.entries.is_empty() && !self.busy() {
            ui.label(
                RichText::new("No .mha / .mhd files in this folder.")
                    .italics()
                    .color(Color32::GRAY),
            );
            return action;
        }

        let rows: Vec<usize> = self.visible().collect();
        let mut open_one = None;
        let mut toggle = None;
        // The manifest's patient per row, when the folder has a valid one.
        let manifest = self.valid_manifest().cloned();
        egui::ScrollArea::both()
            .id_salt("metaimage_list_scroll")
            .show(ui, |ui| {
                let mut table = TableBuilder::new(ui)
                    .id_salt(("metaimage_list_table", manifest.is_some()))
                    .striped(true)
                    .resizable(true)
                    .vscroll(false)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(24.0))
                    .column(Column::initial(240.0).at_least(100.0));
                if manifest.is_some() {
                    table = table.column(Column::initial(150.0).at_least(60.0));
                }
                table
                    .column(Column::initial(110.0).at_least(60.0))
                    .column(Column::initial(150.0).at_least(60.0))
                    .column(Column::initial(110.0).at_least(60.0))
                    .column(Column::initial(80.0).at_least(50.0))
                    .column(Column::initial(75.0).at_least(50.0))
                    .column(Column::initial(70.0).at_least(60.0))
                    .column(Column::remainder().at_least(60.0))
                    .header(22.0, |mut h| {
                        let patient = manifest.is_some().then_some("Patient");
                        for title in ["", "File"].into_iter().chain(patient).chain([
                            "Dimensions",
                            "Spacing (mm)",
                            "Type",
                            "Orientation",
                            "Size",
                            "Modality",
                            "",
                        ]) {
                            h.col(|ui| {
                                ui.strong(title);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(22.0, rows.len(), |mut row| {
                            let i = rows[row.index()];
                            let e = &self.entries[i];
                            match &e.header {
                                Ok(h) => {
                                    row.col(|ui| {
                                        let mut on = self.selected.contains(&i);
                                        if ui.checkbox(&mut on, "").changed() {
                                            toggle = Some((i, on));
                                        }
                                    });
                                    row.col(|ui| {
                                        let r = ui
                                            .add(
                                                egui::Label::new(&e.name)
                                                    .sense(egui::Sense::click()),
                                            )
                                            .on_hover_text(format!(
                                                "{}\nDouble-click to open",
                                                e.path.display()
                                            ));
                                        if r.double_clicked() {
                                            open_one = Some(i);
                                        }
                                    });
                                    if let Some(m) = &manifest {
                                        row.col(|ui| patient_cell(ui, m, &e.name));
                                    }
                                    row.col(|ui| {
                                        let [x, y, z] = h.dims;
                                        ui.label(format!("{x} × {y} × {z}"));
                                    });
                                    row.col(|ui| {
                                        let [x, y, z] = h.spacing;
                                        ui.label(format!("{x:.3} × {y:.3} × {z:.3}"));
                                    });
                                    row.col(|ui| {
                                        let t = h.element.name().trim_start_matches("MET_");
                                        ui.label(if h.compressed {
                                            format!("{t}, zlib")
                                        } else {
                                            t.to_owned()
                                        });
                                    });
                                    row.col(|ui| {
                                        ui.label(if h.is_axis_aligned() {
                                            "axis-aligned"
                                        } else {
                                            "oblique"
                                        });
                                    });
                                    row.col(|ui| {
                                        ui.label(human_bytes(e.file_bytes));
                                    });
                                    row.col(|ui| {
                                        let current = self.modality[i];
                                        let fixed = manifest
                                            .as_ref()
                                            .and_then(|m| m.entry(&e.name))
                                            .and_then(|en| en.series.modality)
                                            .is_some();
                                        if fixed {
                                            ui.label(current.label())
                                                .on_hover_text("Set by the manifest");
                                            return;
                                        }
                                        egui::ComboBox::from_id_salt(("metaimage_modality", i))
                                            .selected_text(current.label())
                                            .width(60.0)
                                            .show_ui(ui, |ui| {
                                                for m in ModalityChoice::ALL {
                                                    if ui
                                                        .selectable_label(current == m, m.label())
                                                        .clicked()
                                                    {
                                                        self.modality[i] = m;
                                                    }
                                                }
                                            });
                                    });
                                    row.col(|ui| {
                                        if ui.small_button("Open").clicked() {
                                            open_one = Some(i);
                                        }
                                        if !h.notices.is_empty() {
                                            ui.label(
                                                RichText::new("⚠")
                                                    .color(ui.visuals().warn_fg_color),
                                            )
                                            .on_hover_text(h.notices.join("\n"));
                                        }
                                    });
                                }
                                Err(msg) => {
                                    row.col(|_| {});
                                    row.col(|ui| {
                                        ui.label(&e.name)
                                            .on_hover_text(e.path.display().to_string());
                                    });
                                    row.col(|ui| {
                                        ui.label(
                                            RichText::new(msg).color(ui.visuals().error_fg_color),
                                        )
                                        .on_hover_text(msg);
                                    });
                                    for _ in 0..6 + usize::from(manifest.is_some()) {
                                        row.col(|_| {});
                                    }
                                }
                            }
                        });
                    });
            });
        if let Some((i, on)) = toggle {
            if on {
                self.selected.insert(i);
            } else {
                self.selected.remove(&i);
            }
        }
        if let Some(i) = open_one {
            action = Some(self.open([i]));
        }
        action
    }

    /// The conversion form: identity, study scope, destination, and the
    /// running job's progress. Returns the request when the user starts one.
    fn show_convert(&mut self, ui: &mut egui::Ui) -> Option<ConvertRequest> {
        let files: Vec<(PathBuf, ModalityChoice)> = self
            .selected
            .iter()
            .filter(|&&i| self.entries[i].header.is_ok())
            .map(|&i| (self.entries[i].path.clone(), self.modality[i]))
            .collect();
        let running = self.converting();
        let manifest = self.valid_manifest().cloned();
        let invalid_manifest = matches!(self.manifest, ManifestState::Invalid(_));
        // Selected files the manifest lists: their patient and study come
        // from it, not from the form.
        let listed = manifest.as_ref().map_or(0, |m| {
            files
                .iter()
                .filter(|(p, _)| {
                    p.file_name()
                        .is_some_and(|n| m.entry(&n.to_string_lossy()).is_some())
                })
                .count()
        });
        let form_needed = listed < files.len() || files.is_empty();
        let mut request = None;
        let f = &mut self.convert;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong(format!("Convert {} selected file(s) to DICOM", files.len()));
            if manifest.is_some() {
                ui.label(if listed == files.len() {
                    "Patients, studies and attributes come from the manifest.".to_owned()
                } else {
                    format!(
                        "{listed} of them are in the manifest; the other {} get the patient \
                         below.",
                        files.len() - listed
                    )
                });
            }
            ui.add_enabled_ui(!running, |ui| {
                egui::Grid::new("metaimage_convert_form")
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label("Patient ID");
                        ui.add_enabled(
                            form_needed,
                            egui::TextEdit::singleline(&mut f.patient_id).desired_width(220.0),
                        );
                        ui.end_row();
                        ui.label("Patient name");
                        ui.add_enabled(
                            form_needed,
                            egui::TextEdit::singleline(&mut f.patient_name).desired_width(220.0),
                        )
                        .on_hover_text("DICOM person name: Family^Given");
                        ui.end_row();
                        ui.label("Study");
                        ui.add_enabled(
                            form_needed,
                            egui::Checkbox::new(&mut f.study_per_file, "One study per file"),
                        )
                        .on_hover_text(
                            "Off: every file of this folder goes into one study with \
                                 one frame of reference (one session). On: each file is \
                                 its own study, for a folder holding one case per file.",
                        );
                        ui.end_row();
                        ui.label("Destination");
                        ui.horizontal(|ui| {
                            for kind in DestinationKind::ALL {
                                ui.radio_value(&mut f.destination, kind, kind.label());
                            }
                        });
                        ui.end_row();
                    });
            });
            ui.label(
                RichText::new(
                    "Converted series are DERIVED\\SECONDARY with PatientIdentityRemoved = \
                     YES. Floating-point or wide-integer data are quantised to 16 bits; \
                     for MR this writes Rescale Slope/Intercept, which the MR Image IOD \
                     does not define. The same file converts to the same UIDs.",
                )
                .small()
                .weak(),
            );
            ui.horizontal(|ui| {
                let ready = !files.is_empty()
                    && !invalid_manifest
                    && (!form_needed || !f.patient_id.trim().is_empty());
                if running {
                    if ui.button("Cancel").clicked() {
                        f.cancel.store(true, Ordering::Relaxed);
                    }
                } else if ui
                    .add_enabled(ready, egui::Button::new("Convert…"))
                    .on_disabled_hover_text(if invalid_manifest {
                        "The folder's manifest has errors: fix or remove it first."
                    } else {
                        "Select files and give a patient ID."
                    })
                    .clicked()
                {
                    let zip_name = format!(
                        "{}.zip",
                        self.folder
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "metaimage".to_owned())
                    );
                    if let Some(destination) = f.destination.pick("Convert to DICOM", &zip_name) {
                        f.cancel.store(true, Ordering::Relaxed);
                        f.cancel = Arc::new(AtomicBool::new(false));
                        let (tx, rx) = mpsc::channel();
                        f.rx = Some(rx);
                        f.notices.clear();
                        f.state = ConvertState::Running {
                            label: "Starting".to_owned(),
                            fraction: 0.0,
                        };
                        request = Some(ConvertRequest {
                            files: files.clone(),
                            folder: self.folder.clone(),
                            patient_id: f.patient_id.clone(),
                            patient_name: f.patient_name.clone(),
                            study_per_file: f.study_per_file,
                            manifest: manifest.clone(),
                            destination,
                            reply: tx,
                            cancel: Arc::clone(&f.cancel),
                        });
                    }
                }
                match &f.state {
                    ConvertState::Idle => {}
                    ConvertState::Running { label, fraction } => {
                        ui.add(
                            egui::ProgressBar::new(*fraction)
                                .text(label.as_str())
                                .desired_width(360.0)
                                .animate(true),
                        );
                    }
                    ConvertState::Done(msg) => {
                        ui.label(msg);
                    }
                    ConvertState::Failed(msg) => {
                        ui.label(RichText::new(msg).color(ui.visuals().error_fg_color));
                    }
                }
            });
            for n in &f.notices {
                ui.label(RichText::new(format!("⚠ {n}")).color(ui.visuals().warn_fg_color));
            }
        });
        request
    }

    fn poll_convert(&mut self) {
        let f = &mut self.convert;
        let Some(rx) = &f.rx else {
            return;
        };
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(ExportEvent::Progress { label, fraction }) => {
                    f.state = ConvertState::Running { label, fraction };
                }
                Ok(ExportEvent::Notice(n)) => f.notices.push(n),
                Ok(ExportEvent::Done {
                    written,
                    failed,
                    location,
                }) => {
                    f.state = ConvertState::Done(if failed == 0 {
                        format!("{written} instances written to {location}")
                    } else {
                        format!("{written} instances written to {location}, {failed} failed")
                    });
                    finished = true;
                }
                Ok(ExportEvent::Failed(e)) => {
                    f.state = ConvertState::Failed(format!("Conversion failed: {e}"));
                    finished = true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if matches!(f.state, ConvertState::Running { .. }) {
                        f.state = if f.cancel.load(Ordering::Relaxed) {
                            ConvertState::Failed("Conversion cancelled.".to_owned())
                        } else {
                            ConvertState::Failed("Conversion stopped unexpectedly.".to_owned())
                        };
                    }
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            f.rx = None;
        }
    }

    /// Indices of the entries passing the filter.
    fn visible(&self) -> impl Iterator<Item = usize> + '_ {
        let needle = self.filter.trim().to_lowercase();
        (0..self.entries.len()).filter(move |&i| {
            needle.is_empty() || self.entries[i].name.to_lowercase().contains(&needle)
        })
    }

    fn open(&self, indices: impl IntoIterator<Item = usize>) -> MetaImageListAction {
        MetaImageListAction::Open(
            indices
                .into_iter()
                .filter(|&i| self.entries[i].header.is_ok())
                .map(|i| (self.entries[i].path.clone(), self.modality[i]))
                .collect(),
        )
    }
}

/// The manifest's patient of `file_name`, with every attribute on hover.
fn patient_cell(ui: &mut egui::Ui, m: &Manifest, file_name: &str) {
    match m.entry(file_name) {
        Some(e) => {
            let text = if e.patient.name.is_empty() {
                e.patient.id.clone()
            } else {
                format!("{} · {}", e.patient.id, e.patient.name)
            };
            ui.label(text).on_hover_text(e.describe());
        }
        None => {
            ui.label(RichText::new("—").weak())
                .on_hover_text("Not in the manifest: converted with the form's patient");
        }
    }
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}
