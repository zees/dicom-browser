//! Dropping OS files on a connected tree: open or import (plan-85).
//!
//! A drop from Explorer / Finder used to always *open*. When a pane's tab
//! can receive DICOM, the drop now asks: **Open** (the old behaviour, still
//! the default — Enter) or **Import into ‹tab›** (Alt+I). The import is a
//! copy on the Trans-Move worker with a [`TransMoveSource::LocalFiles`]
//! source, started through the same [`DicomBrowserApp::start_copy`] as a
//! plan-81 tab → tab drop, so it refreshes the target the same way.
//!
//! The drop handler only classifies the paths. Walking them, extracting
//! zips and reading the headers run on a worker (the scan), started at once
//! so the counts are known by the time the user decides.
//!
//! [`TransMoveSource::LocalFiles`]: crate::backend::trans_move::TransMoveSource::LocalFiles

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use dicom_dictionary_std::{tags, uids};
use egui::{Color32, RichText};
use walkdir::WalkDir;

use crate::backend::trans_move::{LocalTransMoveInstance, LocalTransMoveSeries, TransMoveSpec};
use crate::backend::watch::ChangedScope;
use crate::dicomhelper::open::open_lenient_until;
use crate::dicomhelper::read::{prim_str, str_at};

use super::DicomBrowserApp;
use super::TempDirGuard;
use super::spawn::{WorkerCtx, spawn_stream};
use super::trans_move::{LocalFileFields, local_series_label};
use super::tree_drop::{CopyJob, CopySource, DropEnd, DropVerdict, import_verdict, target_verdict};
use super::types::TaskResult;

/// Progress is reported every this many files.
const PROGRESS_EVERY: usize = 200;

/// Why *Open* is disabled for a drop today's rules reject.
const OPEN_REFUSED: &str = "Open takes one file or folder, or two files to compare";

/// Ids for scans; a result for any but the open dialog's is dropped.
static NEXT_SCAN_ID: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Classification (UI thread: cheap checks only)
// ---------------------------------------------------------------------------

/// What a dropped path is (plan-85 §3 step 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DroppedKind {
    Folder,
    Zip,
    /// A pcap / pcapng capture (plan-65): opened, never imported.
    Capture,
    /// A `.mha` / `.mhd` image: opened, never imported (its DICOM conversion
    /// is plan-79's own import).
    MetaImage,
    File,
    Missing,
}

impl DroppedKind {
    pub(super) fn of(path: &Path) -> Self {
        if !path.exists() {
            Self::Missing
        } else if path.is_dir() {
            Self::Folder
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        {
            Self::Zip
        } else if super::trace_worker::is_capture_file(path) {
            Self::Capture
        } else if crate::model::metaimage::is_metaimage_path(path) {
            Self::MetaImage
        } else {
            Self::File
        }
    }

    /// Part of what an import copies.
    fn importable(self) -> bool {
        matches!(self, Self::Folder | Self::Zip | Self::File)
    }

    /// Read where it lies (a zip is read from its temporary extract).
    fn in_place(self) -> bool {
        matches!(self, Self::Folder | Self::File)
    }

    fn is_file(self) -> bool {
        matches!(
            self,
            Self::Zip | Self::Capture | Self::MetaImage | Self::File
        )
    }
}

/// What *Open* would do with the drop, as the button's label — or why it
/// can't (the reasons `process_local_paths` ignores such a drop for).
fn open_action(kinds: &[DroppedKind]) -> Result<&'static str, &'static str> {
    use DroppedKind::*;
    match kinds {
        [Folder | Zip] => Ok("Open in new tree tab"),
        [File | Capture | MetaImage] => Ok("Open in viewer"),
        [a, b] if a.is_file() && b.is_file() => Ok("Compare"),
        _ => Err(OPEN_REFUSED),
    }
}

// ---------------------------------------------------------------------------
// The scan (worker)
// ---------------------------------------------------------------------------

/// What the scan is doing, for the dialog's progress line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScanPhase {
    Extracting,
    Scanning,
}

/// A dropped zip, extracted for the scan (plan-85 §6).
#[derive(Clone)]
pub(super) struct Extracted {
    pub zip_path: PathBuf,
    pub zip_name: String,
    pub guard: Arc<TempDirGuard>,
}

/// What the scan found: the copy's source and the dialog's summary.
pub(super) struct ImportScan {
    pub series: Vec<LocalTransMoveSeries>,
    /// Patient + study of every study found, for refreshing the target.
    pub scopes: Vec<ChangedScope>,
    pub patients: usize,
    pub studies: usize,
    pub instances: usize,
    /// Files walked.
    pub files: usize,
    /// Non-DICOM, unreadable, without a SOP Instance UID, or a DICOMDIR.
    pub skipped: usize,
    /// The temporary extracts the files live in: held until the copy ends.
    pub keep: Vec<Arc<TempDirGuard>>,
}

/// One series as the scan builds it.
struct SeriesAcc {
    label: String,
    modality: String,
    instances: Vec<LocalTransMoveInstance>,
}

#[derive(Default)]
struct ScanAcc {
    series: Vec<SeriesAcc>,
    /// (study, series) → index into `series`.
    by_uid: HashMap<(String, String), usize>,
    sop_uids: HashSet<String>,
    patients: HashSet<(String, String)>,
    studies: HashSet<String>,
    scopes: Vec<ChangedScope>,
    scope_keys: HashSet<(String, String)>,
    skipped: usize,
}

impl ScanAcc {
    /// Read one file's header (no pixel data) and file it under its series.
    /// Nothing here is fatal: a file that isn't a usable instance is counted
    /// as skipped. Logs carry no path or UID (they may name the patient).
    fn add(&mut self, path: &Path) {
        let obj = match open_lenient_until(path, tags::PIXEL_DATA) {
            Ok(obj) => obj,
            Err(e) => {
                tracing::debug!("[DROP] import scan: skipped a file that does not parse: {e}");
                self.skipped += 1;
                return;
            }
        };
        let media_class = obj.meta().media_storage_sop_class_uid();
        if media_class.trim_end_matches(['\0', ' ']) == uids::MEDIA_STORAGE_DIRECTORY_STORAGE {
            tracing::debug!("[DROP] import scan: skipped a DICOMDIR");
            self.skipped += 1;
            return;
        }
        let Some(sop_uid) = str_at(&obj, tags::SOP_INSTANCE_UID) else {
            tracing::debug!("[DROP] import scan: skipped a file without SOP Instance UID");
            self.skipped += 1;
            return;
        };
        // The same instance twice in the drop is copied once.
        if !self.sop_uids.insert(sop_uid) {
            tracing::debug!("[DROP] import scan: a duplicate instance is copied once");
            return;
        }
        let study_uid = prim_str(&obj, tags::STUDY_INSTANCE_UID);
        let series_uid = prim_str(&obj, tags::SERIES_INSTANCE_UID);
        let patient_id = prim_str(&obj, tags::PATIENT_ID);
        self.patients
            .insert((patient_id.clone(), prim_str(&obj, tags::PATIENT_NAME)));
        self.studies.insert(study_uid.clone());
        if self
            .scope_keys
            .insert((patient_id.clone(), study_uid.clone()))
        {
            self.scopes.push(ChangedScope {
                patient_id,
                study_instance_uid: Some(study_uid.clone()),
                series_instance_uid: None,
            });
        }

        let fields = LocalFileFields::of(&obj);
        let next = self.series.len();
        let idx = *self.by_uid.entry((study_uid, series_uid)).or_insert(next);
        if idx == next {
            let number = prim_str(&obj, tags::SERIES_NUMBER);
            let description = prim_str(&obj, tags::SERIES_DESCRIPTION);
            let label = match (number.is_empty(), description.is_empty()) {
                (true, true) => "Series".to_owned(),
                (false, true) => format!("Series {number}"),
                (true, false) => description,
                (false, false) => format!("{number} — {description}"),
            };
            self.series.push(SeriesAcc {
                label: local_series_label(&fields.modality, &label),
                modality: fields.modality,
                instances: Vec::new(),
            });
        }
        self.series[idx].instances.push(LocalTransMoveInstance {
            path: path.to_path_buf(),
            instance_number: fields.instance_number,
        });
    }

    fn finish(self, files: usize) -> ImportScan {
        let instances = self.sop_uids.len();
        ImportScan {
            series: self
                .series
                .into_iter()
                .map(|s| LocalTransMoveSeries {
                    series_label: s.label,
                    modality: s.modality,
                    instances: s.instances,
                })
                .collect(),
            scopes: self.scopes,
            patients: self.patients.len(),
            studies: self.studies.len(),
            instances,
            files,
            skipped: self.skipped,
            keep: Vec::new(),
        }
    }
}

/// Walk `roots` (symlinks not followed) and read every file's header,
/// grouping the instances by series. `progress` hears the file count every
/// [`PROGRESS_EVERY`] files. `None` when cancelled; checked per file.
pub(super) fn scan_paths(
    roots: &[PathBuf],
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize),
) -> Option<ImportScan> {
    let mut acc = ScanAcc::default();
    let mut files = 0usize;
    for root in roots {
        for entry in WalkDir::new(root).follow_links(false) {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    tracing::debug!("[DROP] import scan: an entry could not be read: {e}");
                    acc.skipped += 1;
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            files += 1;
            if files.is_multiple_of(PROGRESS_EVERY) {
                progress(files);
            }
            acc.add(entry.path());
        }
    }
    Some(acc.finish(files))
}

/// Start the scan of `items` (the importable ones): extract the zips, then
/// walk everything. Reports under `id`.
fn spawn_scan(id: u64, items: Vec<(PathBuf, DroppedKind)>, cancel: Arc<AtomicBool>, w: WorkerCtx) {
    spawn_stream("drop-import-scan", w, move |w| {
        let mut extracted = Vec::new();
        let zips: Vec<&PathBuf> = items
            .iter()
            .filter(|(_, k)| *k == DroppedKind::Zip)
            .map(|(p, _)| p)
            .collect();
        if !zips.is_empty() {
            w.send(TaskResult::DropImportProgress {
                id,
                phase: ScanPhase::Extracting,
                files: 0,
            });
        }
        for zip_path in zips {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let zip_name = zip_path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            match super::zip_extract::extract_zip_to_temp(zip_path) {
                Ok(guard) => extracted.push(Extracted {
                    zip_path: zip_path.clone(),
                    zip_name,
                    guard: Arc::new(guard),
                }),
                Err(e) => {
                    w.send(TaskResult::DropImportScanned {
                        id,
                        result: Err(format!("{zip_name}: {e}")),
                    });
                    return;
                }
            }
        }
        if !extracted.is_empty() {
            w.send(TaskResult::DropImportExtracted {
                id,
                extracted: extracted.clone(),
            });
        }
        let roots: Vec<PathBuf> = items
            .iter()
            .filter(|(_, k)| k.in_place())
            .map(|(p, _)| p.clone())
            .chain(extracted.iter().map(|e| e.guard.path.clone()))
            .collect();
        w.send(TaskResult::DropImportProgress {
            id,
            phase: ScanPhase::Scanning,
            files: 0,
        });
        let scanned = scan_paths(&roots, &cancel, |files| {
            w.send(TaskResult::DropImportProgress {
                id,
                phase: ScanPhase::Scanning,
                files,
            });
        });
        // Cancelled: nothing to report, and the extracts go with `extracted`.
        if let Some(mut scan) = scanned {
            scan.keep = extracted.into_iter().map(|e| e.guard).collect();
            w.send(TaskResult::DropImportScanned {
                id,
                result: Ok(Box::new(scan)),
            });
        }
    });
}

// ---------------------------------------------------------------------------
// The drop dialog
// ---------------------------------------------------------------------------

/// A pane's tab the drop could be imported into, with its verdict at the
/// drop (a running transfer is applied when drawn: it can end meanwhile).
struct ImportTarget {
    id: u64,
    label: String,
    verdict: DropVerdict,
}

enum ScanState {
    Running { phase: ScanPhase, files: usize },
    Done(Box<ImportScan>),
    Failed(String),
}

/// The open drop dialog (plan-85 §3). Dropping it cancels its scan.
pub(super) struct DropImport {
    id: u64,
    /// Every dropped path, what *Open* takes.
    paths: Vec<PathBuf>,
    /// The importable ones, read in place (for the verdicts).
    in_place: Vec<PathBuf>,
    /// "folder D:\export\case17", or "3 items".
    title: String,
    open: Result<&'static str, &'static str>,
    targets: Vec<ImportTarget>,
    selected: usize,
    cancel: Arc<AtomicBool>,
    state: ScanState,
    extracted: Vec<Extracted>,
}

impl Drop for DropImport {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl DropImport {
    /// Whether a result under `id` is this dialog's (§5.1).
    fn owns(&self, id: u64) -> bool {
        self.id == id
    }

    fn on_progress(&mut self, id: u64, phase: ScanPhase, files: usize) -> bool {
        if !self.owns(id) || !matches!(self.state, ScanState::Running { .. }) {
            return false;
        }
        self.state = ScanState::Running { phase, files };
        true
    }

    fn on_scanned(&mut self, id: u64, result: Result<Box<ImportScan>, String>) -> bool {
        if !self.owns(id) {
            return false;
        }
        self.state = match result {
            Ok(scan) => ScanState::Done(scan),
            Err(e) => ScanState::Failed(e),
        };
        true
    }

    /// The selected target's verdict now.
    fn verdict(&self, running: bool) -> DropVerdict {
        match self.targets.get(self.selected) {
            Some(t) => effective(&t.verdict, running),
            None => DropVerdict::Refuse("No tab to import into"),
        }
    }
}

/// A verdict taken at the drop, with the transfer slot as it is now.
fn effective(verdict: &DropVerdict, running: bool) -> DropVerdict {
    match verdict {
        DropVerdict::Accept if running => DropVerdict::Refuse("A transfer is running"),
        v => v.clone(),
    }
}

/// "412 DICOM instances · 2 patients · …" as (text, warn) parts; the patient
/// count warns when there are several.
fn summary_parts(scan: &ImportScan) -> Vec<(String, bool)> {
    let n = |count: usize, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    let mut parts = vec![
        (
            n(scan.instances, "DICOM instance", "DICOM instances"),
            false,
        ),
        (n(scan.patients, "patient", "patients"), scan.patients > 1),
        (n(scan.studies, "study", "studies"), false),
        (n(scan.series.len(), "series", "series"), false),
    ];
    if scan.skipped > 0 {
        parts.push((
            format!("{} skipped", n(scan.skipped, "other file", "other files")),
            false,
        ));
    }
    parts
}

enum DialogAction {
    Open,
    Import,
    Cancel,
}

impl DicomBrowserApp {
    /// The tabs a drop could be imported into: the focused pane's, then the
    /// other pane's in a split. The pointer can't pick one (plan-85 §2).
    fn pane_tab_indices(&self) -> Vec<usize> {
        let mut tabs = vec![self.active_browser];
        if let Some(other) = self.other_pane_tab()
            && other != self.active_browser
        {
            tabs.push(other);
        }
        tabs
    }

    /// The first pane tab that can receive a copy at all, for the hover
    /// overlay and the menu (no path is known there).
    fn receiving_pane_tab(&self) -> Option<usize> {
        self.pane_tab_indices().into_iter().find(|&bi| {
            target_verdict(&DropEnd::of(&self.browser_tabs[bi]), false) == DropVerdict::Accept
        })
    }

    /// Some pane's tab can receive an import (the File menu's entries).
    pub(super) fn can_import_into_pane(&self) -> bool {
        self.receiving_pane_tab().is_some()
    }

    /// Offer `paths` for import (plan-85 §3): classify them and, when
    /// something is importable and a pane's tab accepts it, open the drop
    /// dialog and start the scan. `Err` (with the reason) when there is no
    /// choice to offer; the caller then opens the drop as before.
    pub(super) fn offer_drop_import(&mut self, paths: Vec<PathBuf>) -> Result<(), String> {
        let kinds: Vec<DroppedKind> = paths.iter().map(|p| DroppedKind::of(p)).collect();
        let items: Vec<(PathBuf, DroppedKind)> = paths
            .iter()
            .cloned()
            .zip(kinds.iter().copied())
            .filter(|(_, k)| k.importable())
            .collect();
        if items.is_empty() {
            return Err(
                "nothing to import: captures and MetaImage files are opened, not \
                        imported"
                    .to_owned(),
            );
        }
        let in_place: Vec<PathBuf> = items
            .iter()
            .filter(|(_, k)| k.in_place())
            .map(|(p, _)| p.clone())
            .collect();
        let targets: Vec<ImportTarget> = self
            .pane_tab_indices()
            .into_iter()
            .map(|bi| {
                let tab = &self.browser_tabs[bi];
                ImportTarget {
                    id: tab.id,
                    label: tab.label(),
                    verdict: import_verdict(&in_place, &DropEnd::of(tab), false),
                }
            })
            .collect();
        let Some(selected) = targets
            .iter()
            .position(|t| t.verdict == DropVerdict::Accept)
        else {
            return Err(match targets.first().map(|t| &t.verdict) {
                Some(DropVerdict::Refuse(reason)) => (*reason).to_owned(),
                _ => "no tab to import into".to_owned(),
            });
        };
        let title = match (&paths[..], &kinds[..]) {
            ([path], [kind]) => {
                let what = match kind {
                    DroppedKind::Folder => "folder",
                    DroppedKind::Zip => "zip",
                    _ => "file",
                };
                format!("{what} {}", path.display())
            }
            _ => format!("{} items", paths.len()),
        };

        let id = NEXT_SCAN_ID.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        spawn_scan(id, items, Arc::clone(&cancel), self.worker());
        // Replacing an open dialog drops it, which cancels its scan.
        self.drop_import = Some(DropImport {
            id,
            open: open_action(&kinds),
            paths,
            in_place,
            title,
            targets,
            selected,
            cancel,
            state: ScanState::Running {
                phase: ScanPhase::Scanning,
                files: 0,
            },
            extracted: Vec::new(),
        });
        Ok(())
    }

    /// *File → Import … into this tab* (plan-85 phase 3): the picked paths go
    /// to the drop dialog; there is nothing to open instead.
    pub(super) fn import_picked_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if let Err(reason) = self.offer_drop_import(paths) {
            self.status = format!("Import not possible: {reason}.");
        }
    }

    pub(super) fn on_drop_import_progress(&mut self, id: u64, phase: ScanPhase, files: usize) {
        if let Some(d) = self.drop_import.as_mut() {
            d.on_progress(id, phase, files);
        }
    }

    pub(super) fn on_drop_import_extracted(&mut self, id: u64, extracted: Vec<Extracted>) {
        if let Some(d) = self.drop_import.as_mut().filter(|d| d.owns(id)) {
            d.extracted = extracted;
        }
    }

    pub(super) fn on_drop_import_scanned(
        &mut self,
        id: u64,
        result: Result<Box<ImportScan>, String>,
    ) {
        let stale = !self
            .drop_import
            .as_mut()
            .is_some_and(|d| d.on_scanned(id, result));
        if stale {
            tracing::debug!("[DROP] import scan: stale result dropped");
        }
    }

    /// While files hover over the window: a full-window overlay saying what
    /// a drop will do (plan-85 §2). No per-pane highlight: the pointer
    /// position isn't known during an OS drag.
    pub(super) fn show_os_drop_overlay(&self, ctx: &egui::Context) {
        let text = match self.receiving_pane_tab() {
            Some(bi) => format!(
                "Drop to open or import into {}",
                self.browser_tabs[bi].label()
            ),
            None => "Drop to open".to_owned(),
        };
        let rect = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("os_drop_overlay"),
        ));
        painter.rect_filled(rect, 0.0, Color32::from_black_alpha(150));
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(22.0),
            Color32::WHITE,
        );
    }

    /// The drop dialog (plan-85 §3). Drawn early in the frame so its Enter /
    /// Esc are not taken by the tree. Enter = Open, Alt+I = Import, Esc =
    /// Cancel.
    pub(super) fn show_drop_import(&mut self, ctx: &egui::Context) {
        let running = self.trans_move_dialog.is_running();
        let Some(d) = self.drop_import.as_mut() else {
            return;
        };
        let (enter, alt_i, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                i.consume_key(egui::Modifiers::ALT, egui::Key::I),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        });
        let verdict = d.verdict(running);
        let can_import = verdict == DropVerdict::Accept
            && matches!(&d.state, ScanState::Done(scan) if scan.instances > 0);
        let mut action = match (enter, alt_i, esc) {
            (_, _, true) => Some(DialogAction::Cancel),
            (true, _, _) if d.open.is_ok() => Some(DialogAction::Open),
            (_, true, _) if can_import => Some(DialogAction::Import),
            _ => None,
        };
        let mut selected = d.selected;

        egui::Window::new("Dropped files")
            .id(egui::Id::unique("drop_import_dialog"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Dropped:").strong());
                    ui.label(&d.title);
                });
                ui.add_space(4.0);
                let warn = ui.visuals().warn_fg_color;
                let scanning = match &d.state {
                    ScanState::Running { phase, files } => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            match phase {
                                ScanPhase::Extracting => ui.label("Extracting…"),
                                ScanPhase::Scanning => ui.label(format!("Scanning… {files} files")),
                            };
                        });
                        true
                    }
                    ScanState::Done(scan) if scan.instances == 0 => {
                        ui.label(
                            RichText::new(format!(
                                "No DICOM instances found ({} file{} scanned).",
                                scan.files,
                                if scan.files == 1 { "" } else { "s" }
                            ))
                            .color(warn),
                        );
                        false
                    }
                    ScanState::Done(scan) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            for (n, (text, warns)) in summary_parts(scan).into_iter().enumerate() {
                                if n > 0 {
                                    ui.label(" · ");
                                }
                                if warns {
                                    ui.label(RichText::new(text).color(warn).strong())
                                        .on_hover_text(
                                            "The drop holds more than one patient: \
                                             check before importing.",
                                        );
                                } else {
                                    ui.label(text);
                                }
                            }
                        });
                        false
                    }
                    ScanState::Failed(e) => {
                        ui.label(
                            RichText::new(format!("Scan failed: {e}"))
                                .color(ui.visuals().error_fg_color),
                        );
                        false
                    }
                };
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label("Import into:");
                    let current = d
                        .targets
                        .get(selected)
                        .map(|t| t.label.clone())
                        .unwrap_or_default();
                    egui::ComboBox::from_id_salt("drop_import_target")
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            for (n, t) in d.targets.iter().enumerate() {
                                match effective(&t.verdict, running) {
                                    DropVerdict::Refuse(reason) => {
                                        ui.add_enabled(
                                            false,
                                            egui::Button::selectable(false, &t.label),
                                        )
                                        .on_disabled_hover_text(reason);
                                    }
                                    _ => {
                                        ui.selectable_value(&mut selected, n, &t.label);
                                    }
                                }
                            }
                        });
                });
                if let DropVerdict::Refuse(reason) = &verdict {
                    ui.label(RichText::new(*reason).color(ui.visuals().error_fg_color));
                }
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    let open_label = d.open.unwrap_or("Open");
                    let open = ui.add_enabled(
                        d.open.is_ok(),
                        egui::Button::new(RichText::new(open_label).strong()),
                    );
                    let open = match d.open {
                        Err(reason) => open.on_disabled_hover_text(reason),
                        Ok(_) => open,
                    };
                    if open.clicked() {
                        action = Some(DialogAction::Open);
                    }
                    let import = ui.add_enabled(can_import, egui::Button::new("Import"));
                    let import = match &verdict {
                        DropVerdict::Refuse(reason) => import.on_disabled_hover_text(*reason),
                        _ => import,
                    };
                    if import.clicked() {
                        action = Some(DialogAction::Import);
                    }
                    if scanning {
                        ui.spinner();
                    }
                    if ui.button("Cancel").clicked() {
                        action = Some(DialogAction::Cancel);
                    }
                });
                ui.label(
                    RichText::new("Enter = Open, Alt+I = Import, Esc = Cancel")
                        .small()
                        .color(Color32::from_gray(140)),
                );
            });
        d.selected = selected;

        match action {
            None => {}
            Some(DialogAction::Cancel) => self.drop_import = None,
            Some(DialogAction::Open) => {
                let d = self.drop_import.take().expect("checked above");
                self.open_dropped(&d);
            }
            Some(DialogAction::Import) => {
                let mut d = self.drop_import.take().expect("checked above");
                let ScanState::Done(scan) =
                    std::mem::replace(&mut d.state, ScanState::Failed(String::new()))
                else {
                    return;
                };
                let Some(target_id) = d.targets.get(d.selected).map(|t| t.id) else {
                    return;
                };
                let ImportScan {
                    series,
                    scopes,
                    instances,
                    keep,
                    ..
                } = *scan;
                let label = format!(
                    "dropped files ({instances} instance{})",
                    if instances == 1 { "" } else { "s" }
                );
                self.start_copy(
                    CopyJob {
                        source: CopySource::Files {
                            series,
                            in_place: std::mem::take(&mut d.in_place),
                            keep,
                        },
                        spec: TransMoveSpec {
                            studies: Vec::new(),
                            source_label: format!(
                                "Dropped files — {instances} instance{}",
                                if instances == 1 { "" } else { "s" }
                            ),
                        },
                        scopes,
                        label,
                    },
                    target_id,
                    ctx,
                );
            }
        }
    }

    /// *Open* on the drop dialog: today's behaviour, except that a zip the
    /// scan has already extracted opens from that extract (plan-85 §6).
    fn open_dropped(&mut self, d: &DropImport) {
        if let [path] = &d.paths[..]
            && let Some(e) = d.extracted.iter().find(|e| &e.zip_path == path)
        {
            self.on_zip_extracted(Arc::clone(&e.guard), e.zip_name.clone());
            return;
        }
        self.process_local_paths(d.paths.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::{DataElement, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    const CT: &str = "1.2.840.10008.5.1.4.1.1.2";
    const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";

    /// A fresh, empty directory under the OS temp dir, removed on drop.
    fn temp_dir(name: &str) -> TempDirGuard {
        static N: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "drop-import-test-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        TempDirGuard { path }
    }

    fn write(path: &Path, class: &str, patient: &str, study: &str, series: &str, sop: &str) {
        let mut elements = vec![
            DataElement::new(tags::SOP_CLASS_UID, VR::UI, class),
            DataElement::new(tags::PATIENT_ID, VR::LO, patient),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series),
            DataElement::new(tags::MODALITY, VR::CS, "CT"),
        ];
        if !sop.is_empty() {
            elements.push(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop));
        }
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(class)
            .media_storage_sop_instance_uid(if sop.is_empty() { "1.2.3" } else { sop })
            .transfer_syntax(EXPLICIT_VR_LE)
            .build()
            .unwrap();
        InMemDicomObject::from_element_iter(elements)
            .with_exact_meta(meta)
            .write_to_file(path)
            .unwrap();
    }

    fn ct(dir: &Path, name: &str, patient: &str, study: &str, series: &str, sop: &str) {
        write(&dir.join(name), CT, patient, study, series, sop);
    }

    #[test]
    fn a_mixed_drop_is_classified() {
        let dir = temp_dir("classify");
        let root = &dir.path;
        std::fs::create_dir(root.join("folder")).unwrap();
        let file = root.join("a.dcm");
        ct(root, "a.dcm", "P", "1.1", "1.1.1", "1.1.1.1");
        let mha = root.join("image.mha");
        std::fs::write(&mha, b"ObjectType = Image\n").unwrap();
        let zip = root.join("export.ZIP");
        std::fs::write(&zip, b"PK").unwrap();
        // A pcap's magic, little-endian microseconds.
        let pcap = root.join("trace.bin");
        let mut bytes = vec![0xd4, 0xc3, 0xb2, 0xa1];
        bytes.extend([0u8; 20]);
        std::fs::write(&pcap, bytes).unwrap();

        assert_eq!(DroppedKind::of(&root.join("folder")), DroppedKind::Folder);
        assert_eq!(DroppedKind::of(&file), DroppedKind::File);
        assert_eq!(DroppedKind::of(&mha), DroppedKind::MetaImage);
        assert_eq!(DroppedKind::of(&zip), DroppedKind::Zip);
        assert_eq!(DroppedKind::of(&pcap), DroppedKind::Capture);
        assert_eq!(DroppedKind::of(&root.join("gone")), DroppedKind::Missing);

        let importable: Vec<bool> = [
            DroppedKind::Folder,
            DroppedKind::Zip,
            DroppedKind::Capture,
            DroppedKind::MetaImage,
            DroppedKind::File,
            DroppedKind::Missing,
        ]
        .iter()
        .map(|k| k.importable())
        .collect();
        assert_eq!(importable, [true, true, false, false, true, false]);
    }

    #[test]
    fn open_follows_todays_rules() {
        use DroppedKind::*;
        assert_eq!(open_action(&[Folder]), Ok("Open in new tree tab"));
        assert_eq!(open_action(&[Zip]), Ok("Open in new tree tab"));
        assert_eq!(open_action(&[File]), Ok("Open in viewer"));
        assert_eq!(open_action(&[File, File]), Ok("Compare"));
        assert_eq!(open_action(&[Folder, File]), Err(OPEN_REFUSED));
        assert_eq!(open_action(&[File, File, File]), Err(OPEN_REFUSED));
        assert_eq!(open_action(&[File, Missing]), Err(OPEN_REFUSED));
    }

    #[test]
    fn the_scan_groups_counts_and_skips() {
        let dir = temp_dir("scan");
        let root = &dir.path;
        let sub = root.join("nested");
        std::fs::create_dir(&sub).unwrap();
        // Patient A: one study, two series (2 + 1 instances).
        ct(root, "a1.dcm", "A", "1.1", "1.1.1", "1.1.1.1");
        ct(root, "a2.dcm", "A", "1.1", "1.1.1", "1.1.1.2");
        ct(&sub, "a3.dcm", "A", "1.1", "1.1.2", "1.1.2.1");
        // Patient B: one study.
        ct(&sub, "b1.dcm", "B", "2.1", "2.1.1", "2.1.1.1");
        // The same instance twice: copied once.
        ct(&sub, "a1-copy.dcm", "A", "1.1", "1.1.1", "1.1.1.1");
        // Skipped: text, no SOP Instance UID, a DICOMDIR.
        std::fs::write(root.join("README.txt"), b"not dicom at all, just text").unwrap();
        ct(root, "nouid.dcm", "A", "1.1", "1.1.1", "");
        write(
            &root.join("DICOMDIR"),
            uids::MEDIA_STORAGE_DIRECTORY_STORAGE,
            "",
            "",
            "",
            "1.9.9",
        );

        let cancel = AtomicBool::new(false);
        let scan = scan_paths(std::slice::from_ref(root), &cancel, |_| {}).unwrap();
        assert_eq!(scan.files, 8);
        assert_eq!(scan.instances, 4);
        assert_eq!(scan.patients, 2);
        assert_eq!(scan.studies, 2);
        assert_eq!(scan.skipped, 3);
        assert_eq!(scan.series.len(), 3);
        let mut sizes: Vec<usize> = scan.series.iter().map(|s| s.instances.len()).collect();
        sizes.sort_unstable();
        assert_eq!(sizes, [1, 1, 2]);
        assert!(scan.series.iter().all(|s| s.modality == "CT"));
        let mut scopes: Vec<(String, String)> = scan
            .scopes
            .iter()
            .map(|s| (s.patient_id.clone(), s.study_instance_uid.clone().unwrap()))
            .collect();
        scopes.sort();
        assert_eq!(
            scopes,
            [
                ("A".to_owned(), "1.1".to_owned()),
                ("B".to_owned(), "2.1".to_owned())
            ]
        );
        let parts = summary_parts(&scan);
        assert_eq!(parts[0], ("4 DICOM instances".to_owned(), false));
        assert_eq!(parts[1], ("2 patients".to_owned(), true));
        assert_eq!(parts[4], ("3 other files skipped".to_owned(), false));
    }

    #[test]
    fn a_dropped_file_is_scanned_by_itself() {
        let dir = temp_dir("single");
        ct(&dir.path, "one.dcm", "A", "1.1", "1.1.1", "1.1.1.1");
        ct(&dir.path, "other.dcm", "A", "1.1", "1.1.1", "1.1.1.2");
        let cancel = AtomicBool::new(false);
        let scan = scan_paths(&[dir.path.join("one.dcm")], &cancel, |_| {}).unwrap();
        assert_eq!((scan.files, scan.instances), (1, 1));
        assert_eq!(scan.patients, 1);
    }

    #[test]
    fn cancel_stops_the_scan() {
        let dir = temp_dir("cancel");
        for n in 0..(PROGRESS_EVERY * 2) {
            std::fs::write(dir.path.join(format!("{n}.txt")), b"x").unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut reports = 0;
        let scan = scan_paths(std::slice::from_ref(&dir.path), &cancel, |_| {
            reports += 1;
            cancel.store(true, Ordering::Relaxed);
        });
        assert!(scan.is_none());
        assert_eq!(reports, 1, "stopped at the first file after the cancel");
    }

    fn dialog(id: u64) -> DropImport {
        DropImport {
            id,
            paths: Vec::new(),
            in_place: Vec::new(),
            title: String::new(),
            open: Err(OPEN_REFUSED),
            targets: vec![ImportTarget {
                id: 7,
                label: "PACS".to_owned(),
                verdict: DropVerdict::Accept,
            }],
            selected: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            state: ScanState::Running {
                phase: ScanPhase::Scanning,
                files: 0,
            },
            extracted: Vec::new(),
        }
    }

    fn empty_scan() -> Box<ImportScan> {
        Box::new(ScanAcc::default().finish(0))
    }

    #[test]
    fn stale_scan_ids_are_dropped() {
        let mut d = dialog(5);
        assert!(!d.on_progress(4, ScanPhase::Scanning, 200));
        assert!(!d.on_scanned(4, Ok(empty_scan())));
        assert!(matches!(d.state, ScanState::Running { files: 0, .. }));
        assert!(d.on_progress(5, ScanPhase::Scanning, 200));
        assert!(matches!(d.state, ScanState::Running { files: 200, .. }));
        assert!(d.on_scanned(5, Ok(empty_scan())));
        assert!(matches!(d.state, ScanState::Done(_)));
        // A late progress report doesn't turn a finished scan back.
        assert!(!d.on_progress(5, ScanPhase::Scanning, 400));
    }

    #[test]
    fn closing_the_dialog_cancels_its_scan() {
        let d = dialog(1);
        let cancel = Arc::clone(&d.cancel);
        drop(d);
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn a_running_transfer_refuses_the_selected_target() {
        let d = dialog(1);
        assert_eq!(d.verdict(false), DropVerdict::Accept);
        assert_eq!(
            d.verdict(true),
            DropVerdict::Refuse("A transfer is running")
        );
    }
}
