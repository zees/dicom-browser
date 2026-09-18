//! Self-contained workspace export: a `.dwz` (DICOM Workspace Zipped) archive
//! bundling the workspace recipe **plus every DICOM file needed** to rebuild the
//! exported viewer tabs.
//!
//! A plain `.json` workspace is a *recipe*: loading it re-fetches everything
//! from the original archives, which is useless once those archives are gone,
//! moved, or unreachable. A `.dwz` needs no archive at all — it is opened
//! against one synthetic filesystem connection over its own extracted contents
//! (see `workspace_restore.rs`).
//!
//! ```text
//! workspace.json      the existing Workspace recipe (schema unchanged)
//! data/<sop>.dcm      every bundled DICOM instance, flat, keyed by SOP UID
//! files/<n>.dcm       originals of local-file diff sides (if any)
//! ```
//!
//! The layout inside `data/` is irrelevant to resolution: the filesystem backend
//! indexes recursively and resolves an instance by SOP UID within the root.
//!
//! **What gets bundled** is not derived from viewer state (which is not a
//! complete manifest) but from the [`RecordingBackend`] wrapping each browser
//! tab's backend: exactly the instances the session fetched. A patient-scoped
//! export keeps only the recorded instances whose patient matches.
//!
//! **No de-identification.** DICOM is copied verbatim, matching the existing
//! Create Zip export, and `workspace.json` itself carries demographics — a
//! `.dwz` is fully identifiable in both halves. The export dialog says so.
//!
//! [`RecordingBackend`]: crate::backend::recording_backend::RecordingBackend

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use crate::backend::recording_backend::RecordedInstance;
use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip};
use crate::backend::{DicomBackend, RetrieveRef};
use crate::workspace::{DiffSideRecipe, Workspace};

use super::DicomBrowserApp;
use super::TempDirGuard;
use super::types::{PatientTag, TabGroup};

/// File extension of a self-contained workspace archive.
pub(super) const DWZ_EXT: &str = "dwz";
/// Recipe entry inside the archive.
pub(super) const BUNDLE_RECIPE: &str = "workspace.json";
/// Directory holding the bundled DICOM instances.
pub(super) const BUNDLE_DATA_DIR: &str = "data";
/// Directory holding copies of local (non-archive) source files.
pub(super) const BUNDLE_FILES_DIR: &str = "files";

/// The Export dialog's live input.
pub(super) struct ExportDialog {
    /// The patient to export, or `None` for the whole session.
    pub scope: Option<PatientTag>,
    pub name: String,
    pub description: String,
}

/// Progress messages from the export worker.
pub(super) enum ExportMsg {
    Progress {
        label: &'static str,
        done: usize,
        total: usize,
    },
    Done(PathBuf),
    Error(String),
}

/// State behind the export progress dialog.
pub(super) struct ExportProgress {
    rx: Receiver<ExportMsg>,
    label: &'static str,
    done: usize,
    total: usize,
    /// `None` while the worker runs; then the destination path or the error.
    outcome: Option<Result<PathBuf, String>>,
    /// Viewer tabs the export scope dropped, listed rather than silently
    /// omitted (a cross-patient diff, or a tab still waiting for its object).
    skipped: Vec<String>,
    /// Whether the outcome has already been mirrored into the status bar.
    reported: bool,
}

impl ExportProgress {
    /// Drain the worker channel. Returns `true` while work is still in flight,
    /// so the caller keeps the UI repainting.
    pub fn poll(&mut self) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(ExportMsg::Progress { label, done, total }) => {
                    self.label = label;
                    self.done = done;
                    self.total = total;
                }
                Ok(ExportMsg::Done(path)) => self.outcome = Some(Ok(path)),
                Ok(ExportMsg::Error(e)) => self.outcome = Some(Err(e)),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if self.outcome.is_none() {
                        self.outcome = Some(Err("Export worker stopped unexpectedly".to_owned()));
                    }
                    break;
                }
            }
        }
        self.outcome.is_none()
    }

    pub fn label(&self) -> &str {
        self.label
    }

    /// Completion fraction of the current phase, if it has a known total.
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| self.done as f32 / self.total as f32)
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.done, self.total)
    }

    pub fn outcome(&self) -> Option<&Result<PathBuf, String>> {
        self.outcome.as_ref()
    }

    pub fn skipped(&self) -> &[String] {
        &self.skipped
    }

    /// The status-bar line for a finished export, once.
    fn take_status(&mut self) -> Option<String> {
        if self.reported {
            return None;
        }
        let line = match self.outcome.as_ref()? {
            Ok(path) => format!("Exported workspace to {}", path.display()),
            Err(e) => format!("Workspace export failed: {e}"),
        };
        self.reported = true;
        Some(line)
    }
}

impl DicomBrowserApp {
    /// Open the Export dialog for the whole session or for one patient,
    /// pre-filling a suggested name.
    pub(super) fn open_export_workspace_dialog(&mut self, scope: Option<PatientTag>) {
        let name = match &scope {
            Some(tag) => {
                let who = crate::ui::tree_view::format_person_name(&tag.name);
                let who = if who.is_empty() {
                    tag.id.trim().to_owned()
                } else {
                    who
                };
                if who.is_empty() {
                    chrono::Local::now()
                        .format("Workspace %Y-%m-%d")
                        .to_string()
                } else {
                    format!("{who} {}", chrono::Local::now().format("%Y-%m-%d"))
                }
            }
            None => chrono::Local::now()
                .format("Workspace %Y-%m-%d")
                .to_string(),
        };
        self.workspace_export = Some(ExportDialog {
            scope,
            name,
            description: String::new(),
        });
    }

    /// Gather the recipe + the file manifest for the dialog's scope, ask for a
    /// destination, and run the export on a background thread.
    ///
    /// The dialog stays open until the export is actually under way, so
    /// dismissing the file picker (or hitting a scope with nothing in it) does
    /// not throw away what the user typed.
    pub(super) fn commit_export_workspace(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.workspace_export.as_ref() else {
            return;
        };
        let name = dialog.name.trim().to_owned();
        if name.is_empty() {
            self.status = "Workspace name is required".to_owned();
            return;
        }
        let description = {
            let d = dialog.description.trim();
            (!d.is_empty()).then(|| d.to_owned())
        };
        let group = dialog.scope.clone().map(TabGroup::of);

        let mut ws = self.gather_workspace_for(name.clone(), description, group.as_ref());
        let skipped = self.tabs_outside_scope(group.as_ref());
        // Local diff sides live outside every archive, so their originals are
        // copied into `files/` and the recipe re-pointed at the bundle-relative
        // name. Must happen before the recipe is serialized.
        let mut entries = bundle_local_files(&mut ws);

        let manifest = self.export_manifest(group.as_ref());
        if manifest.is_empty() && ws.tabs.is_empty() {
            self.status = "Nothing to export for this scope".to_owned();
            return;
        }

        let Some(dest) = rfd::FileDialog::new()
            .set_file_name(format!("{}.{DWZ_EXT}", crate::workspace::slugify(&name)))
            .add_filter("Self-contained workspace", &[DWZ_EXT])
            .save_file()
        else {
            return;
        };

        // The recipe is written into a scratch directory that outlives the zip
        // thread (the guard moves into it).
        let guard = match scratch_dir() {
            Ok(g) => Arc::new(g),
            Err(e) => {
                self.status = format!("Export failed: {e}");
                return;
            }
        };
        let recipe_path = guard.path.join(BUNDLE_RECIPE);
        if let Err(e) = crate::workspace::save_to_path(&ws, &recipe_path) {
            self.status = format!("Export failed: write {BUNDLE_RECIPE}: {e}");
            return;
        }
        entries.push(ZipEntry {
            archive_path: BUNDLE_RECIPE.to_owned(),
            source: recipe_path,
        });

        let (tx, rx) = std::sync::mpsc::channel();
        self.workspace_export = None;
        self.workspace_export_progress = Some(ExportProgress {
            rx,
            label: "Preparing…",
            done: 0,
            total: manifest.len(),
            outcome: None,
            skipped,
            reported: false,
        });
        self.status = format!(
            "Exporting '{name}' ({} instance(s), {} tab(s))…",
            manifest.len(),
            ws.tabs.len()
        );

        let ctx = ctx.clone();
        std::thread::spawn(move || {
            run_export(manifest, entries, dest, tx, &ctx);
            drop(guard);
            ctx.request_repaint();
        });
    }

    /// Poll the running export, if any: keep the UI repainting while it runs,
    /// and mirror the result into the status bar once it finishes.
    pub(super) fn poll_workspace_export(&mut self, ctx: &egui::Context) {
        let Some(progress) = self.workspace_export_progress.as_mut() else {
            return;
        };
        if progress.poll() {
            ctx.request_repaint();
        } else if let Some(status) = progress.take_status() {
            self.status = status;
        }
    }

    /// Labels of the viewer tabs a patient-scoped export leaves out — a
    /// cross-patient diff, or a tab whose object has not arrived yet, neither of
    /// which belongs to any one patient. Empty for a whole-session export.
    fn tabs_outside_scope(&self, group: Option<&TabGroup>) -> Vec<String> {
        let Some(group) = group else {
            return Vec::new();
        };
        self.instance_tabs
            .iter()
            .filter(|tab| !tab.group.same_tab(group))
            .map(|tab| tab.label.clone())
            .collect()
    }

    /// The file manifest: every instance the session fetched, in browser-tab
    /// order, de-duplicated by SOP UID across connections and — for a
    /// patient-scoped export — filtered to that patient.
    ///
    /// Each entry keeps the backend it was fetched through, so the export
    /// re-retrieves it from the archive that actually has it.
    fn export_manifest(
        &self,
        group: Option<&TabGroup>,
    ) -> Vec<(Arc<dyn DicomBackend>, RecordedInstance)> {
        let want = group.and_then(|g| g.patient());
        let mut seen: HashSet<String> = HashSet::new();
        let mut manifest = Vec::new();
        for bt in &self.browser_tabs {
            let Some(backend) = bt.backend.clone() else {
                continue;
            };
            for entry in bt.instance_record.snapshot() {
                // An entry whose patient could not be read stays in a
                // whole-session export and drops out of a patient-scoped one.
                // `PatientAttrs::key` is the same `(id, name)` identity
                // `PatientTag::key` groups the Viewer's patient tabs by, so a
                // scope can never disagree with the tab it was started from.
                if let Some(want) = want
                    && entry.patient.as_ref().is_none_or(|p| p.key() != want.key())
                {
                    continue;
                }
                if seen.insert(entry.sop_uid.clone()) {
                    manifest.push((Arc::clone(&backend), entry));
                }
            }
        }
        manifest
    }
}

/// Copy the local (non-archive) sides of diff tabs into `files/` and re-point
/// the recipe at the bundle-relative names, so a restored bundle no longer
/// depends on those paths still existing on this machine.
fn bundle_local_files(ws: &mut Workspace) -> Vec<ZipEntry> {
    let mut entries: Vec<ZipEntry> = Vec::new();
    for tab in &mut ws.tabs {
        let Some(diff) = tab.diff.as_mut() else {
            continue;
        };
        for side in [&mut diff.left, &mut diff.right] {
            let DiffSideRecipe::Local { path, .. } = side else {
                continue;
            };
            let source = PathBuf::from(&*path);
            if !source.is_file() {
                log::warn!("[EXPORT] local diff source is gone: {}", source.display());
                continue;
            }
            let archive_path = format!("{BUNDLE_FILES_DIR}/{}.dcm", entries.len());
            entries.push(ZipEntry {
                archive_path: archive_path.clone(),
                source,
            });
            *path = archive_path;
        }
    }
    entries
}

/// Retrieve every manifest instance, then write the archive. Runs off the UI
/// thread; `entries` already holds the recipe and any `files/` copies.
fn run_export(
    manifest: Vec<(Arc<dyn DicomBackend>, RecordedInstance)>,
    mut entries: Vec<ZipEntry>,
    dest: PathBuf,
    tx: Sender<ExportMsg>,
    ctx: &egui::Context,
) {
    let total = manifest.len();
    let mut failed = 0usize;
    let mut done = 0usize;
    let mut scratch: Vec<PathBuf> = Vec::new();

    // A manifest can span several source connections, so batch per backend
    // (plan-32 §4): each batch then runs at that backend's own parallelism
    // instead of one instance at a time across the whole export.
    //
    // `get_instance` — not `get_instance_object` — because the filesystem
    // backend overrides it to return the real file path; going through objects
    // would copy every local instance to a temp file first.
    let mut by_backend: Vec<(Arc<dyn DicomBackend>, Vec<RecordedInstance>)> = Vec::new();
    for (backend, inst) in manifest {
        match by_backend
            .iter_mut()
            .find(|(b, _)| Arc::ptr_eq(b, &backend))
        {
            Some((_, group)) => group.push(inst),
            None => by_backend.push((backend, vec![inst])),
        }
    }

    for (backend, group) in by_backend {
        let items: Vec<RetrieveRef> = group
            .iter()
            .map(|inst| {
                RetrieveRef::new(
                    &inst.study_uid,
                    &inst.series_uid,
                    &inst.sop_uid,
                    &inst.sop_class_uid,
                )
            })
            .collect();
        crate::backend::run_batch_with(
            &items,
            backend.retrieve_parallelism(),
            |item| {
                backend.get_instance(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    &item.sop_class_uid,
                )
            },
            // Annotated: `is_scratch_retrieval(&path)` would otherwise pin the
            // batch's item type to the unsized `Path` rather than `PathBuf`.
            &mut |_, item, result: Result<PathBuf, _>| {
                match result {
                    Ok(path) => {
                        if is_scratch_retrieval(&path) {
                            scratch.push(path.clone());
                        }
                        entries.push(ZipEntry {
                            archive_path: format!(
                                "{BUNDLE_DATA_DIR}/{}.dcm",
                                safe_name(&item.sop_uid)
                            ),
                            source: path,
                        });
                    }
                    Err(e) => {
                        failed += 1;
                        log::warn!("[EXPORT] retrieve {}: {e}", item.sop_uid);
                    }
                }
                done += 1;
                let _ = tx.send(ExportMsg::Progress {
                    label: "Retrieving instances…",
                    done,
                    total,
                });
                ctx.request_repaint();
            },
        );
    }

    // `run_zip` reports on its own channel; forward it as export progress so the
    // dialog shows one continuous run.
    let (zip_tx, zip_rx) = std::sync::mpsc::channel::<ZipResult>();
    let zip_ctx = ctx.clone();
    let writer = std::thread::spawn(move || {
        run_zip(entries, dest, zip_tx, || zip_ctx.request_repaint());
    });
    let mut result: Option<Result<PathBuf, String>> = None;
    for msg in zip_rx {
        match msg {
            ZipResult::Progress { done, total } => {
                let _ = tx.send(ExportMsg::Progress {
                    label: "Writing archive…",
                    done,
                    total,
                });
                ctx.request_repaint();
            }
            ZipResult::Done(path) => result = Some(Ok(path)),
            ZipResult::Error(e) => result = Some(Err(e)),
        }
    }
    let _ = writer.join();

    // The archive is written; drop the throwaway copies remote retrieval made.
    for path in scratch {
        let _ = std::fs::remove_file(path);
    }

    let _ = tx.send(match result {
        Some(Ok(path)) if failed == 0 => ExportMsg::Done(path),
        Some(Ok(path)) => ExportMsg::Error(format!(
            "Wrote {} but {failed} instance(s) could not be retrieved — see the log",
            path.display()
        )),
        Some(Err(e)) => ExportMsg::Error(e),
        None => ExportMsg::Error("Archive writer produced no result".to_owned()),
    });
    ctx.request_repaint();
}

/// A scratch directory for the serialized recipe, removed with its guard.
fn scratch_dir() -> Result<TempDirGuard, String> {
    let path = std::env::temp_dir().join(format!("dicom-browser-dwz-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).map_err(|e| format!("create temp dir: {e}"))?;
    Ok(TempDirGuard { path })
}

/// True for the throwaway file the default [`DicomBackend::get_instance`] writes
/// for a backend that has no local file: `<os temp>/<uuid>.dcm`, directly in the
/// OS temp directory. A file-backed backend returns a real archive path, which
/// must never be deleted — hence checking both the parent directory and that the
/// stem is a UUID.
fn is_scratch_retrieval(path: &Path) -> bool {
    path.parent() == Some(std::env::temp_dir().as_path())
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("dcm"))
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
}

/// A SOP UID reduced to characters every zip reader and filesystem accepts.
fn safe_name(sop_uid: &str) -> String {
    sop_uid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{DiffRecipe, TabKind, TabRecipe};

    fn diff_tab(left: DiffSideRecipe, right: DiffSideRecipe) -> TabRecipe {
        TabRecipe {
            connection_address: String::new(),
            kind: TabKind::Diff,
            study_uid: None,
            series_uid: None,
            sop_uid: None,
            sop_class_uid: None,
            reg_sop_uid: None,
            label: "DIFF".to_owned(),
            mpr: None,
            diff: Some(DiffRecipe { left, right }),
            patient: None,
        }
    }

    #[test]
    fn local_diff_sides_are_rewritten_into_the_bundle() {
        let dir = std::env::temp_dir().join(format!("dwz_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let present = dir.join("a.dcm");
        std::fs::write(&present, b"x").unwrap();

        let mut ws = Workspace::new_header("T".to_owned(), None);
        ws.tabs.push(diff_tab(
            DiffSideRecipe::Local {
                path: present.to_string_lossy().into_owned(),
                sop_uid: "1.1".to_owned(),
                label: "a".to_owned(),
            },
            DiffSideRecipe::Remote {
                connection_address: "dimse://AET@host:104".to_owned(),
                study_uid: "1".to_owned(),
                series_uid: "1.2".to_owned(),
                sop_uid: "1.2.3".to_owned(),
                sop_class_uid: "1.2.840.10008.5.1.4.1.1.2".to_owned(),
                label: "b".to_owned(),
            },
        ));

        let entries = bundle_local_files(&mut ws);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].archive_path, "files/0.dcm");
        assert_eq!(entries[0].source, present);
        let diff = ws.tabs[0].diff.as_ref().unwrap();
        assert!(matches!(
            &diff.left,
            DiffSideRecipe::Local { path, .. } if path == "files/0.dcm"
        ));
        // The remote side is untouched: the bundle resolves it by UID.
        assert!(matches!(&diff.right, DiffSideRecipe::Remote { .. }));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A local side whose file has vanished keeps its absolute path (the restore
    /// then reports the tab as skipped) rather than pointing into an empty slot.
    #[test]
    fn missing_local_side_is_left_alone() {
        let gone = std::env::temp_dir().join("definitely-not-here-9e1f.dcm");
        let mut ws = Workspace::new_header("T".to_owned(), None);
        ws.tabs.push(diff_tab(
            DiffSideRecipe::Local {
                path: gone.to_string_lossy().into_owned(),
                sop_uid: "1.1".to_owned(),
                label: "a".to_owned(),
            },
            DiffSideRecipe::Local {
                path: gone.to_string_lossy().into_owned(),
                sop_uid: "1.2".to_owned(),
                label: "b".to_owned(),
            },
        ));
        assert!(bundle_local_files(&mut ws).is_empty());
    }

    #[test]
    fn only_uuid_named_temp_files_count_as_scratch() {
        let temp = std::env::temp_dir();
        assert!(is_scratch_retrieval(
            &temp.join(format!("{}.dcm", uuid::Uuid::new_v4()))
        ));
        // A filesystem archive that happens to live under /tmp must survive.
        assert!(!is_scratch_retrieval(&temp.join("CT001.dcm")));
        assert!(!is_scratch_retrieval(
            &temp
                .join("archive")
                .join(format!("{}.dcm", uuid::Uuid::new_v4()))
        ));
    }

    #[test]
    fn sop_uids_become_safe_file_names() {
        assert_eq!(safe_name("1.2.840.113619"), "1.2.840.113619");
        assert_eq!(safe_name("1.2/../3"), "1.2_.._3");
    }
}
