//! Editing attribute tabs: who may edit, and the save worker (plan-55).
//!
//! The viewer edits its object in memory and asks for a save through
//! [`EditRequest`]. Writing the file, re-indexing it and gathering the tree
//! update happen here, on a worker thread; applying the result to the trees,
//! caches and other tabs is `task_handler::attr_saved`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dicom_object::DefaultDicomObject;

use super::DicomBrowserApp;
use super::types::{
    EditTarget, FileStamp, FolderUpdate, SaveTreeTarget, SavedInstance, TabContent, TaskResult,
};
use crate::backend::edit::EditableStore;
use crate::ui::attribute_editor::{EditCapability, EditRequest};

/// Why a tab that is not editable is not, as the viewer shows it.
pub(super) const READ_ONLY_NOT_FOLDER: &str = "only instances in a folder connection can be edited";
pub(super) const READ_ONLY_NOT_LOCATED: &str = "its file could not be located in the folder index";

/// The instance's file, looked up on the worker that fetches the object. Never
/// called on the UI thread: it reads the index.
pub(super) fn locate_for_edit(
    store: Option<&Arc<dyn EditableStore>>,
    instance: &crate::backend::InstanceRef,
) -> Option<PathBuf> {
    let store = store?;
    let sop_uid = &instance.sop_uid;
    match store.instance_path(&instance.study_uid, &instance.series_uid, sop_uid) {
        Ok(path) => Some(path),
        Err(e) => {
            log::warn!("[EDIT] cannot locate {sop_uid} for editing: {e}");
            None
        }
    }
}

/// How the save went wrong before anything was written.
enum Refusal {
    /// The file changed on disk since it was loaded.
    Conflict(String),
    Other(String),
}

impl DicomBrowserApp {
    /// The edit target for an attribute tab opened from browser tab `bi`, if
    /// that tab is a folder connection.
    pub(super) fn edit_target_of(&self, bi: usize) -> Option<EditTarget> {
        let tab = self.browser_tabs.get(bi)?;
        Some(EditTarget {
            store: tab.edit_backend.clone()?,
            opened: None,
        })
    }

    /// Give a freshly loaded attribute tab its edit capability: editable when
    /// it has a target and the worker located its file.
    pub(super) fn apply_edit_capability(
        viewer: &mut crate::ui::attribute_editor::AttributeEditorDialog,
        edit: &mut Option<EditTarget>,
        tab_path: &mut PathBuf,
        obj: DefaultDicomObject,
        edit_path: Option<PathBuf>,
        review_before_save: bool,
    ) {
        match (edit.as_mut(), edit_path) {
            (Some(target), Some(path)) => {
                target.opened = FileStamp::of(&path);
                *tab_path = path.clone();
                viewer.open_object(path, obj);
                viewer.set_review_before_save(review_before_save);
                viewer.set_edit_capability(EditCapability::Editable);
            }
            (Some(_), None) => {
                *edit = None;
                viewer.view_object(obj);
                viewer.set_edit_capability(EditCapability::ReadOnly(
                    READ_ONLY_NOT_LOCATED.to_owned(),
                ));
            }
            (None, _) => {
                viewer.view_object(obj);
                viewer
                    .set_edit_capability(EditCapability::ReadOnly(READ_ONLY_NOT_FOLDER.to_owned()));
            }
        }
    }

    /// Every open folder connection whose root holds `path`: their index and
    /// tree must learn about the write.
    pub(super) fn save_tree_targets(&self, path: &Path) -> Vec<SaveTreeTarget> {
        self.browser_tabs
            .iter()
            .filter_map(|t| {
                let store = t.edit_backend.clone()?;
                let watch = t.watch_backend.clone()?;
                store.contains(path).then(|| SaveTreeTarget {
                    browser_id: t.id,
                    store,
                    watch,
                })
            })
            .collect()
    }

    /// Handle a request from the attribute viewer in tab `tab_idx`.
    pub(super) fn handle_attribute_edit_request(
        &mut self,
        tab_idx: usize,
        request: EditRequest,
        ctx: &egui::Context,
    ) {
        if matches!(request, EditRequest::CloseTab) {
            self.remove_tab(tab_idx);
            if self.active_tab > tab_idx {
                self.active_tab -= 1;
            }
            self.active_tab = self
                .active_tab
                .min(self.instance_tabs.len().saturating_sub(1));
            return;
        }
        let Some(tab) = self.instance_tabs.get_mut(tab_idx) else {
            return;
        };
        let tab_id = tab.id;
        let TabContent::Attribute { viewer, edit, .. } = &mut tab.content else {
            return;
        };
        let Some(target) = edit.clone() else {
            viewer.report_save_failure("This tab is read-only.".to_owned());
            return;
        };
        let Some(original) = viewer.file_path() else {
            return;
        };

        // Reload: re-read the file, dropping the edits.
        if matches!(request, EditRequest::Reload) {
            viewer.set_saving(true);
            let tx = self.task_tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = crate::dicomhelper::open::open_lenient(&original).map(|obj| {
                    Box::new(SavedInstance {
                        stamp: FileStamp::of(&original),
                        path: original,
                        obj,
                        save_as: false,
                        reloaded: true,
                        updates: Vec::new(),
                        touched: Vec::new(),
                        indexed: false,
                    })
                });
                let _ = tx.send(TaskResult::AttributeSaved { tab_id, result });
                ctx.request_repaint();
            });
            return;
        }

        let (dest, save_as, check_conflict) = match request {
            EditRequest::Save => (original.clone(), false, true),
            EditRequest::SaveOverwrite => (original.clone(), false, false),
            EditRequest::SaveAs(path) => (path, true, false),
            EditRequest::Reload | EditRequest::CloseTab => unreachable!("handled above"),
        };
        let refusal = if check_conflict && FileStamp::of(&dest) != target.opened {
            Some(Refusal::Conflict(format!(
                "{} changed on disk since it was opened.",
                dest.display()
            )))
        } else if save_as
            && dest
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("part"))
        {
            Some(Refusal::Other(
                "`.part` is reserved for files being written.".to_owned(),
            ))
        } else {
            None
        };
        let TabContent::Attribute { viewer, .. } = &mut self.instance_tabs[tab_idx].content else {
            return;
        };
        match refusal {
            Some(Refusal::Conflict(msg)) => {
                viewer.report_conflict(msg);
                return;
            }
            Some(Refusal::Other(msg)) => {
                viewer.report_save_failure(msg);
                return;
            }
            None => {}
        }
        let Some(obj) = viewer.edited_object() else {
            return;
        };
        viewer.set_saving(true);

        let targets = self.save_tree_targets(&dest);
        // The tab's own store re-indexes even when the browser tab it came
        // from has been closed since; a *Save As* elsewhere uses the store
        // whose root holds the new file.
        let reindex = if target.store.contains(&dest) {
            Some(Arc::clone(&target.store))
        } else {
            targets.first().map(|t| Arc::clone(&t.store))
        };
        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result =
                save_worker(&obj, &dest, save_as, reindex.as_deref(), &targets).map(Box::new);
            let _ = tx.send(TaskResult::AttributeSaved { tab_id, result });
            ctx.request_repaint();
        });
    }

    /// How many attribute tabs hold unsaved edits.
    pub(super) fn dirty_attribute_tabs(&self) -> usize {
        self.instance_tabs
            .iter()
            .filter(
                |t| matches!(&t.content, TabContent::Attribute { viewer, .. } if viewer.is_dirty()),
            )
            .count()
    }

    /// Closing the window with unsaved attribute edits asks first.
    pub(super) fn guard_unsaved_edits_on_close(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quit_confirmed
            && self.dirty_attribute_tabs() > 0
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quit_confirm = true;
        }
        if !self.quit_confirm {
            return;
        }
        let dirty = self.dirty_attribute_tabs();
        let mut quit = false;
        let mut cancel = false;
        egui::Window::new("Unsaved attribute edits")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "{dirty} attribute tab(s) have unsaved edits. Quitting discards them."
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    quit = ui.button("Quit without saving").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if quit {
            self.quit_confirm = false;
            self.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if cancel || dirty == 0 {
            self.quit_confirm = false;
            crate::RESTART_ON_EXIT.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Re-index rewritten files and gather each affected tree's update. Runs on a
/// worker thread. Shared by the attribute editor's save (plan-55 §7.2) and the
/// bulk *Modify / Anonymize* run (plan-56 §2).
///
/// `paths` may name files that no longer exist — an original renamed away —
/// which the re-index treats as removals. The index is one SQLite file shared
/// by every folder connection, keyed by path, so one re-index serves them
/// all; each tree then reads its own root's view of the touched studies.
pub(super) fn gather_rewrite(
    store: &dyn EditableStore,
    targets: &[SaveTreeTarget],
    paths: &[PathBuf],
) -> (
    Vec<(u64, FolderUpdate)>,
    Vec<crate::backend::watch::TouchedSeries>,
) {
    let failed = || FolderUpdate {
        failed: true,
        ..FolderUpdate::default()
    };
    let delta = match store.reindex_files(paths) {
        Ok(delta) => delta,
        Err(e) => {
            log::warn!("[EDIT] re-index after writing failed: {e}");
            return (
                targets.iter().map(|t| (t.browser_id, failed())).collect(),
                Vec::new(),
            );
        }
    };
    let studies = delta.study_uids();
    let updates = targets
        .iter()
        .map(|t| {
            let update = match t.watch.refresh_studies(&studies) {
                Ok(fresh) => FolderUpdate {
                    touched_studies: studies.clone(),
                    fresh,
                    series: Vec::new(),
                    failed: false,
                },
                Err(e) => {
                    log::warn!("[EDIT] refresh after writing failed: {e}");
                    failed()
                }
            };
            (t.browser_id, update)
        })
        .collect();
    (updates, delta.touched)
}

/// Write, re-read, re-index (plan-55 §7.1–7.2). Runs on a worker thread.
fn save_worker(
    obj: &DefaultDicomObject,
    dest: &Path,
    save_as: bool,
    reindex: Option<&dyn EditableStore>,
    targets: &[SaveTreeTarget],
) -> Result<SavedInstance, String> {
    crate::dicomhelper::write::write_atomic(obj, dest)?;
    // What the tab shows from now on is what is on disk, not what was meant
    // to be written.
    let written = crate::dicomhelper::open::open_lenient(dest)
        .map_err(|e| format!("the file was written but cannot be read back: {e}"))?;
    let stamp = FileStamp::of(dest);
    let indexed = reindex.is_some();
    let (updates, touched) = match reindex {
        Some(store) => gather_rewrite(store, targets, &[dest.to_path_buf()]),
        None => (Vec::new(), Vec::new()),
    };
    Ok(SavedInstance {
        path: dest.to_path_buf(),
        obj: written,
        stamp,
        save_as,
        reloaded: false,
        updates,
        touched,
        indexed,
    })
}
