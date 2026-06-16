//! "Create Zip file…" tab.
//!
//! Opened from the tree-view context menu on any level of the DICOM hierarchy
//! (Patient / Study / Series / Instance). It shows the scope as a checkbox tree
//! while, in the background, the app:
//!   1. queries the hierarchy below the selected scope (series + instances), and
//!   2. retrieves every instance into a temporary folder.
//!
//! Instances that have already landed in the temp folder are drawn in a brighter
//! font. The user can prune the selection at any level (deselecting a parent
//! clears its children; individual children can be re-checked afterwards) and
//! finally press **Zip it** to write the checked subset into a hierarchical
//! `.zip` archive at a location of their choosing.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use egui::{Color32, RichText, Ui};

// ---------------------------------------------------------------------------
// Messages from the background worker (see app::create_zip_worker)
// ---------------------------------------------------------------------------

/// Series metadata discovered by a SERIES-level query.
pub struct SeriesSeed {
    pub series_uid: String,
    pub modality: String,
    pub description: String,
}

/// Instance metadata discovered by an IMAGE-level query.
pub struct InstanceSeed {
    pub sop_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
}

pub enum ZipMsg {
    /// Series of a study have been queried.
    SeriesFound {
        study_uid: String,
        series: Vec<SeriesSeed>,
    },
    /// Instances of a series have been queried.
    InstancesFound {
        study_uid: String,
        series_uid: String,
        instances: Vec<InstanceSeed>,
    },
    /// A non-fatal query error (one study/series failed).
    QueryError(String),
    /// All hierarchy querying finished.
    QueryDone,
    /// One instance file has been written into the temp folder.
    Retrieved { sop_uid: String, path: PathBuf },
    /// Retrieval of one instance failed (non-fatal).
    RetrieveError { sop_uid: String, error: String },
    /// All retrieval finished.
    RetrieveDone,
}

// ---------------------------------------------------------------------------
// Tree model
// ---------------------------------------------------------------------------

struct InstanceNode {
    sop_uid: String,
    #[allow(dead_code)]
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
        return if s.desired_check { Tri::Checked } else { Tri::Unchecked };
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
        return if st.desired_check { Tri::Checked } else { Tri::Unchecked };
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
    if all_checked {
        Tri::Checked
    } else if all_unchecked {
        Tri::Unchecked
    } else {
        Tri::Partial
    }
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
    if all_checked {
        Tri::Checked
    } else if all_unchecked {
        Tri::Unchecked
    } else {
        Tri::Partial
    }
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

// ---------------------------------------------------------------------------
// Zip writing
// ---------------------------------------------------------------------------

/// Future de-identification mode. Today only `None` is wired up — the files are
/// written into the archive verbatim. To add de-identification later, extend
/// this enum and the `match` in [`load_for_zip`] (parse → strip PHI → re-serialize).
enum DeidMode {
    None,
}

/// Read the bytes that should go into the archive for one source file.
///
/// This is the seam for future de-identification: today it returns the file
/// verbatim, but a future `DeidMode::Basic` arm could parse the object, remove
/// patient-identifying attributes, and re-encode it before zipping.
fn load_for_zip(source: &Path, mode: &DeidMode) -> std::io::Result<Vec<u8>> {
    match mode {
        DeidMode::None => std::fs::read(source),
    }
}

struct ZipEntry {
    archive_path: String,
    source: PathBuf,
}

enum ZipResult {
    Progress { done: usize, total: usize },
    Done(PathBuf),
    Error(String),
}

enum ZipStatus {
    Idle,
    Running { done: usize, total: usize },
    Done(PathBuf),
    Error(String),
}

fn run_zip(entries: Vec<ZipEntry>, dest: PathBuf, tx: Sender<ZipResult>, ctx: egui::Context) {
    let total = entries.len();
    let file = match std::fs::File::create(&dest) {
        Ok(f) => f,
        Err(e) => {
            let _ = tx.send(ZipResult::Error(format!("Create {}: {e}", dest.display())));
            ctx.request_repaint();
            return;
        }
    };
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for (idx, entry) in entries.into_iter().enumerate() {
        let ZipEntry {
            archive_path,
            source,
        } = entry;
        let bytes = match load_for_zip(&source, &DeidMode::None) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("create_zip: skipping {}: {e}", source.display());
                continue;
            }
        };
        if let Err(e) = zip.start_file(archive_path.as_str(), opts) {
            let _ = tx.send(ZipResult::Error(format!("Zip entry {archive_path}: {e}")));
            ctx.request_repaint();
            return;
        }
        if let Err(e) = zip.write_all(&bytes) {
            let _ = tx.send(ZipResult::Error(format!("Write {archive_path}: {e}")));
            ctx.request_repaint();
            return;
        }
        let _ = tx.send(ZipResult::Progress { done: idx + 1, total });
        ctx.request_repaint();
    }

    match zip.finish() {
        Ok(_) => {
            let _ = tx.send(ZipResult::Done(dest));
        }
        Err(e) => {
            let _ = tx.send(ZipResult::Error(format!("Finalize archive: {e}")));
        }
    }
    ctx.request_repaint();
}

/// Replace characters that are illegal in path components and trim trailing
/// dots/whitespace (Windows). Returns `_` for an otherwise-empty result.
fn sanitize(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| {
            if "\\/:*?\"<>|".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = mapped.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() {
        "_".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Sanitize `label`, but fall back to `fallback` (e.g. a UID) when the label has
/// no meaningful content (empty, only separators, or only whitespace).
fn sanitize_or(label: &str, fallback: &str) -> String {
    let meaningful = label
        .chars()
        .any(|c| c.is_alphanumeric());
    if meaningful {
        sanitize(label)
    } else {
        sanitize(fallback)
    }
}

// ---------------------------------------------------------------------------
// Tab
// ---------------------------------------------------------------------------

const AVAILABLE_COLOR: Color32 = Color32::from_rgb(232, 232, 236);
const MISSING_COLOR: Color32 = Color32::from_rgb(120, 120, 128);

/// Owns the per-tab temporary folder and removes it on drop.
///
/// Both the tab and the background worker (and any in-flight zip-writer thread)
/// hold an `Arc` to the same guard, so the folder is deleted only once the
/// *last* holder is gone — whichever finishes last. This avoids racing the
/// worker that is still copying files in when the tab is closed early.
pub struct TempDirGuard {
    pub path: PathBuf,
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.path.exists() {
            if let Err(e) = std::fs::remove_dir_all(&self.path) {
                log::warn!("create_zip: temp folder cleanup failed ({}): {e}", self.path.display());
            }
        }
    }
}

pub struct CreateZipTab {
    /// Long label shown on tab hover.
    pub context_label: String,
    patient_name: String,
    patient_id: String,
    studies: Vec<StudyNode>,

    rx: Option<Receiver<ZipMsg>>,
    query_done: bool,
    retrieve_done: bool,
    query_errors: Vec<String>,
    /// Files retrieved before their instance node existed in the tree.
    pending_retrieved: HashMap<String, PathBuf>,
    /// Retrieval errors received before their instance node existed.
    pending_errors: HashMap<String, String>,

    /// Shared handle to the temp folder; the folder is removed when this and
    /// the worker's handle are both dropped. Held so the retrieved files stay
    /// on disk for as long as the tab is open (including while zipping).
    temp_guard: Arc<TempDirGuard>,
    /// Set on drop so the background worker stops retrieving early.
    cancel: Arc<AtomicBool>,

    // ── Zip step ──────────────────────────────────────────────────────────
    zip_rx: Option<Receiver<ZipResult>>,
    zip_status: ZipStatus,
}

impl CreateZipTab {
    pub fn new(
        context_label: String,
        patient_name: String,
        patient_id: String,
        temp_guard: Arc<TempDirGuard>,
        cancel: Arc<AtomicBool>,
        rx: Receiver<ZipMsg>,
    ) -> Self {
        Self {
            context_label,
            patient_name,
            patient_id,
            studies: Vec::new(),
            rx: Some(rx),
            query_done: false,
            retrieve_done: false,
            query_errors: Vec::new(),
            pending_retrieved: HashMap::new(),
            pending_errors: HashMap::new(),
            temp_guard,
            cancel,
            zip_rx: None,
            zip_status: ZipStatus::Idle,
        }
    }

    // ── Seeding (called by the app to build the initial scope tree) ───────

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
        if let Some(st) = self.studies.iter_mut().find(|s| s.study_uid == study_uid) {
            if let Some(s) = st.series.iter_mut().find(|s| s.series_uid == series_uid) {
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
    }

    // ── Message handling ──────────────────────────────────────────────────

    fn poll(&mut self, ctx: &egui::Context) {
        // Drain into a buffer first so the receiver borrow ends before we call
        // the &mut self handlers.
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
        let got_any = !msgs.is_empty();
        for msg in msgs {
            self.apply_msg(msg);
        }
        if disconnected {
            // Worker gone; assume everything that was coming has arrived.
            self.query_done = true;
            self.retrieve_done = true;
            self.rx = None;
        }
        if got_any {
            self.apply_pending();
        }
        // Poll the zip writer.
        let mut zip_disconnected = false;
        if let Some(rx) = &self.zip_rx {
            loop {
                match rx.try_recv() {
                    Ok(ZipResult::Progress { done, total }) => {
                        self.zip_status = ZipStatus::Running { done, total };
                    }
                    Ok(ZipResult::Done(path)) => {
                        self.zip_status = ZipStatus::Done(path);
                        zip_disconnected = true;
                    }
                    Ok(ZipResult::Error(e)) => {
                        self.zip_status = ZipStatus::Error(e);
                        zip_disconnected = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        zip_disconnected = true;
                        break;
                    }
                }
            }
        }
        if zip_disconnected {
            self.zip_rx = None;
        }
        // Keep the UI repainting while background work is in flight.
        if !self.query_done
            || !self.retrieve_done
            || matches!(self.zip_status, ZipStatus::Running { .. })
        {
            ctx.request_repaint();
        }
    }

    fn apply_msg(&mut self, msg: ZipMsg) {
        match msg {
            ZipMsg::SeriesFound { study_uid, series } => {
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
            ZipMsg::InstancesFound {
                study_uid,
                series_uid,
                instances,
            } => {
                if let Some(st) = self.studies.iter_mut().find(|s| s.study_uid == study_uid) {
                    if let Some(s) = st.series.iter_mut().find(|s| s.series_uid == series_uid) {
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
            }
            ZipMsg::QueryError(e) => self.query_errors.push(e),
            ZipMsg::QueryDone => {
                self.query_done = true;
                for st in &mut self.studies {
                    st.loading = false;
                    for s in &mut st.series {
                        s.loading = false;
                    }
                }
            }
            ZipMsg::Retrieved { sop_uid, path } => {
                if !self.mark_retrieved(&sop_uid, &path) {
                    self.pending_retrieved.insert(sop_uid, path);
                }
            }
            ZipMsg::RetrieveError { sop_uid, error } => {
                if !self.mark_error(&sop_uid, &error) {
                    self.pending_errors.insert(sop_uid, error);
                }
            }
            ZipMsg::RetrieveDone => self.retrieve_done = true,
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

    // ── Counts ────────────────────────────────────────────────────────────

    /// (total instances known, retrieved instances).
    fn retrieval_counts(&self) -> (usize, usize) {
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
    fn selection_counts(&self) -> (usize, usize) {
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

    fn collect_entries(&self) -> Vec<ZipEntry> {
        let mut out = Vec::new();
        let patient_dir = sanitize_or(
            &format!("{}_{}", self.patient_id, self.patient_name),
            "patient",
        );
        for st in &self.studies {
            let study_dir = sanitize_or(
                &format!("{}_{}", st.date, st.description),
                &st.study_uid,
            );
            for s in &st.series {
                let series_dir = sanitize_or(
                    &format!("{}_{}", s.modality, s.description),
                    &s.series_uid,
                );
                for i in &s.instances {
                    if i.checked && i.available {
                        if let Some(path) = &i.path {
                            out.push(ZipEntry {
                                archive_path: format!(
                                    "{}/{}/{}/{}.dcm",
                                    patient_dir,
                                    study_dir,
                                    series_dir,
                                    sanitize(&i.sop_uid)
                                ),
                                source: path.clone(),
                            });
                        }
                    }
                }
            }
        }
        out
    }

    // ── Rendering ─────────────────────────────────────────────────────────

    pub fn show_inline(&mut self, ui: &mut egui::Ui) {
        self.poll(ui.ctx());

        let (total, available) = self.retrieval_counts();
        let (checked, ready) = self.selection_counts();

        // ── Header ────────────────────────────────────────────────────────
        ui.horizontal(|ui| {
            ui.strong("Create Zip file");
            ui.weak(&self.context_label);
        });
        ui.add_space(2.0);

        // ── Query status ───────────────────────────────────────────────────
        if !self.query_done {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label("Querying hierarchy…");
            });
        }

        // ── Retrieval progress ─────────────────────────────────────────────
        if !self.retrieve_done {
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
                    .color(Color32::from_rgb(120, 200, 120)),
            );
        } else {
            ui.label(
                RichText::new(format!(
                    "{available} / {total} instances available ({} failed to retrieve).",
                    total - available
                ))
                .color(Color32::from_rgb(220, 180, 80)),
            );
        }

        if !self.query_errors.is_empty() {
            ui.label(
                RichText::new(format!(
                    "⚠ {} query problem(s) — some items may be missing.",
                    self.query_errors.len()
                ))
                .color(Color32::from_rgb(220, 180, 80)),
            )
            .on_hover_text(self.query_errors.join("\n"));
        }

        ui.separator();

        // ── Action toolbar ─────────────────────────────────────────────────
        ui.horizontal(|ui| {
            let zip_running = matches!(self.zip_status, ZipStatus::Running { .. });
            let can_zip = self.retrieve_done && ready > 0 && !zip_running;
            let resp = ui
                .add_enabled(can_zip, egui::Button::new("📦 Zip it…"))
                .on_disabled_hover_text(if !self.retrieve_done {
                    "Wait for all instances to be retrieved"
                } else if ready == 0 {
                    "Select at least one available instance"
                } else {
                    "Zipping…"
                });
            if resp.clicked() {
                self.start_zip(ui.ctx());
            }

            ui.separator();
            ui.label(format!("Selected: {checked} instance(s)"));
            if checked != ready {
                ui.weak(format!("({ready} ready)"));
            }
        });

        match &self.zip_status {
            ZipStatus::Idle => {}
            ZipStatus::Running { done, total } => {
                let frac = if *total == 0 {
                    0.0
                } else {
                    *done as f32 / *total as f32
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("Writing archive: {done} / {total}"))
                        .animate(true),
                );
            }
            ZipStatus::Done(path) => {
                ui.label(
                    RichText::new(format!("✔ Archive written: {}", path.display()))
                        .color(Color32::from_rgb(120, 200, 120)),
                );
            }
            ZipStatus::Error(e) => {
                ui.label(RichText::new(format!("Zip failed: {e}")).color(Color32::RED));
            }
        }

        ui.separator();

        // ── Selection tree ─────────────────────────────────────────────────
        egui::ScrollArea::vertical()
            .id_salt("create_zip_tree")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Self::show_tree(
                    ui,
                    &mut self.studies,
                    &self.patient_name,
                    &self.patient_id,
                );
            });
    }

    /// Render the checkbox tree. Free function over the fields it needs so the
    /// egui closures borrow disjoint data rather than all of `self`.
    fn show_tree(
        ui: &mut Ui,
        studies: &mut Vec<StudyNode>,
        patient_name: &str,
        patient_id: &str,
    ) {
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
            ui.indent(("zip_stu", si), |ui| {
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
                    ui.indent(("zip_ser", si, ri), |ui| {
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
                                if s.modality.is_empty() { "??" } else { &s.modality },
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
                            ui.indent(("zip_inst", si, ri, ii), |ui| {
                                ui.horizontal(|ui| {
                                    let inst = &mut studies[si].series[ri].instances[ii];
                                    let mut checked = inst.checked;
                                    if ui
                                        .add(egui::Checkbox::without_text(&mut checked))
                                        .clicked()
                                    {
                                        inst.checked = checked;
                                    }
                                    let inst = &studies[si].series[ri].instances[ii];
                                    let uid_tail = {
                                        let u = &inst.sop_uid;
                                        &u[u.len().saturating_sub(12)..]
                                    };
                                    let label = format!(
                                        "🖼 #{} […{}]",
                                        inst.instance_number, uid_tail
                                    );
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

    fn start_zip(&mut self, ctx: &egui::Context) {
        let entries = self.collect_entries();
        if entries.is_empty() {
            self.zip_status = ZipStatus::Error("Nothing selected to zip.".to_owned());
            return;
        }
        let default_name = format!(
            "{}.zip",
            sanitize_or(
                &format!("{}_{}", self.patient_id, self.patient_name),
                "dicom_export"
            )
        );
        let Some(dest) = rfd::FileDialog::new()
            .set_file_name(default_name)
            .add_filter("Zip archive", &["zip"])
            .save_file()
        else {
            return;
        };

        let (tx, rx) = std::sync::mpsc::channel();
        self.zip_rx = Some(rx);
        self.zip_status = ZipStatus::Running {
            done: 0,
            total: entries.len(),
        };
        let ctx = ctx.clone();
        // Hold a temp-folder handle for the lifetime of the zip thread so the
        // sources stay on disk even if the tab is closed mid-zip.
        let guard = Arc::clone(&self.temp_guard);
        std::thread::spawn(move || {
            run_zip(entries, dest, tx, ctx);
            drop(guard);
        });
    }
}

impl Drop for CreateZipTab {
    fn drop(&mut self) {
        // Tell the worker to stop retrieving. The temp folder itself is removed
        // by `TempDirGuard` once every holder (this tab and the worker) is gone.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Tri-state checkbox helper
// ---------------------------------------------------------------------------

/// Render a tri-state checkbox. Returns `Some(new_value)` when clicked: a click
/// on a fully-checked box clears it; a click on an unchecked or partial box
/// selects everything below.
fn tri_checkbox(ui: &mut Ui, state: Tri) -> Option<bool> {
    let mut checked = matches!(state, Tri::Checked);
    let resp = ui.add(
        egui::Checkbox::without_text(&mut checked).indeterminate(matches!(state, Tri::Partial)),
    );
    if resp.clicked() {
        Some(checked)
    } else {
        None
    }
}
