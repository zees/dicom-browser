//! Workspace load/restore: rebuild a saved session — reattach the archive
//! connections, re-open the viewer tabs, and apply the saved per-viewer
//! settings once each tab's data has streamed in.
//!
//! The viewer workers take UIDs + a backend directly (not tree indices), so a
//! tab is rebuilt without first populating the patient tree: reattach the
//! connection, then spawn the same worker the interactive open path uses. The
//! saved [`MprState`] is stashed in `pending_workspace_mpr` and applied by the
//! task handler once the volume (and, for RT tabs, the structures) arrive.
//!
//! v1 restores the four core image-viewer kinds (series / RTSTRUCT / SEG / KOS).
//! Other kinds are not saved (see `workspace_ops.rs`), so nothing is silently
//! dropped here.
//!
//! A `.dwz` bundle (`workspace_export.rs`) takes the same path with
//! [`RestoreSource::Bundle`]: instead of reattaching the recipe's archives, the
//! extracted directory becomes one synthetic filesystem connection that every
//! tab resolves against by UID. That connection has to be *indexed* before any
//! instance resolves, so a bundle restore is two-phase — the tabs are re-opened
//! from `try_finish_bundle_restore` once the scan reports back.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::backend::DicomBackend;
use crate::config::{Connection, FileSystemConfig};
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::mpr_viewer::{LoadedInstanceRef, MprViewer, PatientInfo};
use crate::ui::sr_viewer::SrViewer;
use crate::workspace::{DiffSideRecipe, MprState, TabKind, Workspace};

use super::DicomBrowserApp;
use super::browser_tab::BrowserTab;
use super::tree_actions::patient_info_from_tag;
use super::types::{
    DiffSelection, DiffSource, PatientTag, SpecializedViewAction, TabContent, TabGroup, TabId,
    TaskResult, ViewerTabInit,
};

/// Where a diff's local side lives now. A `.dwz` export rewrites local sides to
/// the bundle-relative `files/<n>.dcm`, so a relative path resolves inside the
/// extraction directory; anything absolute is a plain recipe's original path.
fn resolve_local_side(path: &str, bundle: Option<&BundleCtx>) -> PathBuf {
    let path = Path::new(path);
    match bundle {
        Some(b) if path.is_relative() => b.dir.join(path),
        _ => path.to_path_buf(),
    }
}

/// The demographics a tab recipe recorded, if any.
fn recipe_patient(recipe: &crate::workspace::TabRecipe) -> Option<PatientTag> {
    recipe.patient.as_ref().map(|p| PatientTag {
        id: p.id.clone(),
        name: p.name.clone(),
        birth_date: p.birth_date.clone(),
        sex: p.sex.clone(),
    })
}

/// How a loaded workspace interacts with the current session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RestoreMode {
    /// Close current connections and viewer tabs first, then restore.
    Replace,
    /// Keep the current session and add the workspace's connections/tabs.
    Merge,
}

/// Where a restored workspace's DICOM comes from. Orthogonal to
/// [`RestoreMode`], which decides what happens to the *current* session.
pub(super) enum RestoreSource {
    /// A `.json` recipe: reattach its archives and re-fetch from them.
    Recipe,
    /// A `.dwz` bundle: everything is served from the extracted archive, and
    /// the recipe's own `connection_address` values are ignored.
    Bundle(Arc<super::TempDirGuard>),
}

/// The one extracted-bundle connection every tab of a `.dwz` restores against.
struct BundleCtx {
    backend: Arc<dyn DicomBackend>,
    /// Extraction root, used to resolve the bundle-relative `files/` paths.
    dir: PathBuf,
}

/// A bundle whose browser tab is still indexing; its tabs are re-opened when
/// the scan completes (see [`DicomBrowserApp::try_finish_bundle_restore`]).
pub(super) struct PendingBundleRestore {
    /// Browser tab whose scan we are waiting for.
    pub browser_id: u64,
    pub dir: PathBuf,
    pub workspace: Box<Workspace>,
}

/// Result of attaching a workspace connection to a browser tab.
enum Attached {
    /// A new tab was created for this connection.
    Created(usize),
    /// An existing tab on the same address was reused (Merge mode); its tree and
    /// any in-flight query are left untouched.
    Reused,
}

/// MPR settings awaiting application after a restored tab's data loads.
pub(super) struct PendingMpr {
    pub state: Box<MprState>,
    /// RT tabs (RTSTRUCT / SEG / KOS) also wait for their structures so
    /// per-structure settings can be matched; series tabs apply on volume-ready.
    pub wait_for_structures: bool,
}

/// Outcome of a restore, surfaced to the user.
pub(super) struct RestoreReport {
    pub restored: usize,
    pub skipped: Vec<String>,
    /// A bundle whose archive is still being indexed; the tabs follow once the
    /// scan finishes, so the counts above are not the final word.
    pub deferred: bool,
}

impl RestoreReport {
    fn done(restored: usize, skipped: Vec<String>) -> Self {
        Self {
            restored,
            skipped,
            deferred: false,
        }
    }

    pub fn summary(&self) -> String {
        if self.deferred {
            return "Indexing workspace bundle…".to_owned();
        }
        if self.skipped.is_empty() {
            format!("Restored {} tab(s)", self.restored)
        } else {
            format!(
                "Restored {} tab(s); skipped {}: {}",
                self.restored,
                self.skipped.len(),
                self.skipped.join("; ")
            )
        }
    }
}

impl DicomBrowserApp {
    /// Apply (and, when complete, clear) the workspace settings stashed for a
    /// tab once its data has loaded. Called from the task handler on
    /// volume-ready (`structures_ready = false`) and structures-ready
    /// (`structures_ready = true`).
    pub(super) fn apply_pending_workspace_mpr(&mut self, tab_id: TabId, structures_ready: bool) {
        let Some(pending) = self.tab_pending.workspace_mpr.get(&tab_id) else {
            return;
        };
        let remove = structures_ready || !pending.wait_for_structures;
        // Clone the settings so the map borrow ends before touching the tab.
        let state = pending.state.clone();
        if let Some(tab) = self.tab_by_id_mut(tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.apply_state(&state);
        }
        if remove {
            self.tab_pending.workspace_mpr.remove(&tab_id);
        }
    }

    /// Restore a workspace into the running app.
    pub(super) fn restore_workspace(
        &mut self,
        ws: Workspace,
        mode: RestoreMode,
        source: RestoreSource,
        ctx: &egui::Context,
    ) -> RestoreReport {
        self.clear_for_restore(mode);
        match source {
            RestoreSource::Recipe => self.restore_from_recipe(ws, mode, ctx),
            RestoreSource::Bundle(guard) => self.begin_bundle_restore(ws, guard),
        }
    }

    /// Replace mode starts from an empty session: drop every viewer tab and
    /// shut down every connection before anything new is attached.
    fn clear_for_restore(&mut self, mode: RestoreMode) {
        if mode == RestoreMode::Replace {
            // Drop all viewer tabs and their pending state.
            self.instance_tabs.clear();
            self.active_tab = 0;
            self.tab_pending.clear();
            // Shut down and drop every browser connection.
            for bt in &mut self.browser_tabs {
                bt.shutdown();
            }
            self.browser_tabs.clear();
        }
    }

    /// Restore a plain `.json` recipe: reattach its archives, then re-open the
    /// tabs against them.
    fn restore_from_recipe(
        &mut self,
        ws: Workspace,
        mode: RestoreMode,
        ctx: &egui::Context,
    ) -> RestoreReport {
        // Make the workspace connections resolvable and persisted, then attach a
        // browser tab per connection (reusing an existing tab in Merge mode).
        // Tabs created here, to be queried/probed below. A reused tab (Merge) is
        // deliberately absent: it may already hold a populated tree or an
        // in-flight query that a refresh would discard.
        let mut fresh_tabs: Vec<(usize, Connection)> = Vec::new();
        for conn in &ws.connections {
            if !self
                .address_bar
                .history
                .iter()
                .any(|c| c.address() == conn.address())
            {
                self.address_bar.history.push(conn.clone());
            }
            if let Attached::Created(idx) = self.attach_connection(conn.clone()) {
                fresh_tabs.push((idx, conn.clone()));
            }
        }

        // The app requires at least one browser tab.
        if self.browser_tabs.is_empty() {
            let id = self.next_browser_id;
            self.next_browser_id += 1;
            self.browser_tabs.push(BrowserTab::new(id));
        }
        if self.active_browser >= self.browser_tabs.len() {
            self.active_browser = 0;
        }

        // A restored browser tab is an ordinary connected tab, so honor the same
        // "Query on Connect" preference the address-bar path does: query now, or
        // just verify the archive is reachable and let the user search. Runs
        // after `active_browser` is valid because `refresh_tab_from_backend`
        // applies the address-bar search term to the active tab only.
        if mode == RestoreMode::Replace {
            // The search term belonged to the session just discarded; leaving it
            // set would silently filter the restored tree.
            self.address_bar.search.clear();
        }
        for (idx, conn) in fresh_tabs {
            if conn.query_on_connect() {
                self.refresh_tab_from_backend(idx);
            } else {
                self.verify_availability_without_query(idx, conn);
            }
        }

        let report = self.restore_tabs(&ws, None, ctx);
        self.persist_address_history();
        report
    }

    /// Re-open every viewer tab of `ws` and apply the saved panel layout.
    /// `bundle` is set only for a `.dwz`, where all tabs share one extracted
    /// filesystem connection.
    ///
    /// `open_recipe` resolves the archive(s) itself (a diff can reference two
    /// connections, or none if both sides are local files), so it — not this
    /// loop — decides restorability.
    fn restore_tabs(
        &mut self,
        ws: &Workspace,
        bundle: Option<&BundleCtx>,
        ctx: &egui::Context,
    ) -> RestoreReport {
        let mut skipped = Vec::new();
        let mut restored = 0usize;
        for recipe in &ws.tabs {
            let tab_id = match self.open_recipe(recipe, bundle, ctx) {
                Some(id) => id,
                None => {
                    skipped.push(match (bundle.is_some(), recipe.kind) {
                        (true, TabKind::FhirResource) => {
                            format!("{} (FHIR resource, not bundled)", recipe.label)
                        }
                        (true, _) => format!("{} (missing from the bundle)", recipe.label),
                        (false, _) => {
                            format!("{} (archive offline or source missing)", recipe.label)
                        }
                    });
                    continue;
                }
            };
            if let Some(state) = &recipe.mpr {
                self.tab_pending.workspace_mpr.insert(
                    tab_id,
                    PendingMpr {
                        state: Box::new(state.clone()),
                        wait_for_structures: matches!(
                            recipe.kind,
                            TabKind::Rtstruct | TabKind::Seg | TabKind::Kos
                        ),
                    },
                );
            }
            restored += 1;
        }

        // Restore panel visibility and the focused tab.
        self.show_browser = ws.show_browser;
        self.show_viewer = ws.show_viewer && !self.instance_tabs.is_empty();
        if let Some(active) = ws.active_tab
            && active < self.instance_tabs.len()
        {
            self.active_tab = active;
        }
        RestoreReport::done(restored, skipped)
    }

    /// Phase one of a `.dwz` restore: attach the extracted archive as its own
    /// browser tab and start indexing it. The viewer tabs cannot be opened yet —
    /// the filesystem backend resolves instances out of its SQLite index, which
    /// does not exist until the scan has run — so they are stashed and re-opened
    /// by [`try_finish_bundle_restore`](Self::try_finish_bundle_restore).
    fn begin_bundle_restore(
        &mut self,
        ws: Workspace,
        guard: Arc<super::TempDirGuard>,
    ) -> RestoreReport {
        let dir = guard.path.clone();
        let address = dir.to_string_lossy().into_owned();
        let conn = Connection::FileSystem(FileSystemConfig::new(address.clone()));

        // Always a fresh tab, never a reused one: the extraction directory is
        // unique per load, and this connection is deliberately not persisted to
        // the address history — it disappears with the temp directory.
        let id = self.next_browser_id;
        self.next_browser_id += 1;
        let mut bt = BrowserTab::new(id);
        bt.address = address.clone();
        let built = crate::backend::recording_backend::build_recording_backend(conn.clone());
        bt.reference_backend = built.reference;
        bt.delete_backend = built.delete;
        bt.watch_backend = built.watch;
        bt.edit_backend = built.edit;
        bt.change_backend = built.changes;
        bt.instance_record = built.record;
        bt.backend = Some(built.backend);
        bt.connection = Some(conn);
        // Set after the backend so the extraction outlives it (mirrors the
        // ordering note in `task_handler/misc.rs::on_zip_extracted`).
        bt.backend_zip_guard = Some(guard);
        self.browser_tabs.push(bt);
        let idx = self.browser_tabs.len() - 1;
        self.active_browser = idx;

        self.address_bar.current = address.clone();
        self.address_bar.editing = address;
        // A leftover search term would filter the bundle's tree — and, worse,
        // the scan that the tab restore waits on.
        self.address_bar.search.clear();
        self.refresh_tab_from_backend(idx);

        self.pending_bundle_restore = Some(PendingBundleRestore {
            browser_id: id,
            dir,
            workspace: Box::new(ws),
        });
        RestoreReport {
            restored: 0,
            skipped: Vec::new(),
            deferred: true,
        }
    }

    /// Phase two of a `.dwz` restore, called from the task handler when a
    /// browser tab finishes its scan. Re-opens the bundle's viewer tabs against
    /// the now-indexed extraction directory.
    pub(super) fn try_finish_bundle_restore(&mut self, browser_id: u64, ctx: &egui::Context) {
        let Some(pending) = self
            .pending_bundle_restore
            .take_if(|p| p.browser_id == browser_id)
        else {
            return;
        };
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed while indexing
        };
        let Some(backend) = self.browser_tabs[bi].backend.clone() else {
            self.status = "Workspace bundle: no backend for the extracted archive".to_owned();
            return;
        };
        self.active_browser = bi;
        let bundle = BundleCtx {
            backend,
            dir: pending.dir,
        };
        let report = self.restore_tabs(&pending.workspace, Some(&bundle), ctx);
        self.status = report.summary();
    }

    /// Give up on a `.dwz` whose extracted archive failed to index — without
    /// this, the restore would stay pending and its tabs would never appear.
    pub(super) fn abandon_bundle_restore(&mut self, browser_id: u64, error: &str) {
        if self
            .pending_bundle_restore
            .take_if(|p| p.browser_id == browser_id)
            .is_some()
        {
            self.status = format!("Workspace bundle could not be indexed: {error}");
        }
    }

    /// Ensure a connected browser tab exists for `conn`, reporting whether one
    /// had to be created. Reuses a tab already on the same address (Merge mode).
    fn attach_connection(&mut self, conn: Connection) -> Attached {
        if self
            .browser_tabs
            .iter()
            .any(|b| b.address == conn.address())
        {
            return Attached::Reused;
        }
        let id = self.next_browser_id;
        self.next_browser_id += 1;
        let mut bt = BrowserTab::new(id);
        bt.address = conn.address().to_owned();
        let built = crate::backend::recording_backend::build_recording_backend(conn.clone());
        bt.reference_backend = built.reference;
        bt.delete_backend = built.delete;
        bt.watch_backend = built.watch;
        bt.edit_backend = built.edit;
        bt.change_backend = built.changes;
        bt.instance_record = built.record;
        bt.backend = Some(built.backend);
        bt.connection = Some(conn);
        self.browser_tabs.push(bt);
        Attached::Created(self.browser_tabs.len() - 1)
    }

    /// Resolve a connection address to its live backend, making that browser tab
    /// active so newly opened viewer tabs record the right origin. `None` if no
    /// connected browser tab has that address.
    fn activate_connection(&mut self, address: &str) -> Option<Arc<dyn DicomBackend>> {
        let idx = self
            .browser_tabs
            .iter()
            .position(|b| b.address == address)?;
        let backend = self.browser_tabs[idx].backend.clone()?;
        self.active_browser = idx;
        Some(backend)
    }

    /// Open a viewer tab for one recipe, spawning its worker, and file it under
    /// the patient the workspace recorded. Returns the new tab's id, or `None`
    /// when the archive isn't connected or a source is gone.
    fn open_recipe(
        &mut self,
        recipe: &crate::workspace::TabRecipe,
        bundle: Option<&BundleCtx>,
        ctx: &egui::Context,
    ) -> Option<TabId> {
        let tab_id = self.open_recipe_kind(recipe, bundle, ctx)?;
        // Workspaces written before demographics were saved (and tabs that had
        // none) leave the tab `Unresolved`; it is re-homed when its object
        // arrives.
        if let Some(tag) = recipe_patient(recipe)
            && let Some(tab) = self.tab_by_id_mut(tab_id)
        {
            // Seed the MPR patient pane too — a restored viewer would otherwise
            // show empty demographics until the user re-opens the series.
            if let TabContent::Mpr { viewer, .. } = &mut tab.content {
                viewer.patient = patient_info_from_tag(&tag);
            }
            tab.group = TabGroup::of(tag);
        }
        // A restored bundle tab lists its registered image sets once the
        // patient's overview, opened from this browser tab, has read them.
        if matches!(recipe.kind, TabKind::Rtstruct | TabKind::RtDose) {
            let browser_id = self.browser_tabs[self.active_browser].id;
            self.attach_bundle_image_sets(tab_id, browser_id);
        }
        Some(tab_id)
    }

    fn open_recipe_kind(
        &mut self,
        recipe: &crate::workspace::TabRecipe,
        bundle: Option<&BundleCtx>,
        ctx: &egui::Context,
    ) -> Option<TabId> {
        // Diff tabs carry two independent sources (each remote or a local file),
        // possibly from different connections, so they resolve their own sources.
        if recipe.kind == TabKind::Diff {
            let diff = recipe.diff.as_ref()?;
            let left = self.ws_build_diff_source(&diff.left, bundle)?;
            let right = self.ws_build_diff_source(&diff.right, bundle)?;
            // Adopt a remote side's connection as the active browser so the tab's
            // origin is recorded (harmless for a local-only diff). A bundle has
            // only the one connection, already active.
            if bundle.is_none() {
                for side in [&diff.left, &diff.right] {
                    if let DiffSideRecipe::Remote {
                        connection_address, ..
                    } = side
                    {
                        self.activate_connection(connection_address);
                        break;
                    }
                }
            }
            return self.open_diff_between(left, right, ctx);
        }

        // FHIR resource tabs are keyed only by study UID (no series). They are
        // a server-side resource, not DICOM, so a bundle cannot rebuild them.
        if recipe.kind == TabKind::FhirResource {
            if bundle.is_some() {
                return None;
            }
            let study_uid = recipe.study_uid.clone()?;
            self.activate_connection(&recipe.connection_address)?;
            return self.open_fhir_imaging_study(ctx, study_uid, TabGroup::Unresolved);
        }

        // Under a bundle the recipe's `connection_address` is ignored: every
        // object resolves by UID inside the one extracted archive.
        let backend = match bundle {
            Some(b) => Arc::clone(&b.backend),
            None => self.activate_connection(&recipe.connection_address)?,
        };
        let study = recipe.study_uid.clone().unwrap_or_default();
        let series = recipe.series_uid.clone()?;
        match recipe.kind {
            TabKind::Series => {
                Some(self.ws_open_series(backend, study, series, &recipe.label, ctx))
            }
            TabKind::Rtstruct => {
                let sop = recipe.sop_uid.clone()?;
                let sop_class = recipe.sop_class_uid.clone().unwrap_or_default();
                Some(self.ws_open_rtstruct(
                    backend,
                    study,
                    series,
                    sop,
                    sop_class,
                    &recipe.label,
                    ctx,
                ))
            }
            TabKind::Seg => Some(self.ws_open_seg(backend, study, series, &recipe.label, ctx)),
            TabKind::Reg => {
                let sop = recipe.sop_uid.clone()?;
                let sop_class = recipe.sop_class_uid.clone().unwrap_or_default();
                Some(self.ws_open_reg(backend, study, series, sop, sop_class, &recipe.label, ctx))
            }
            TabKind::RtDose => {
                let sop = recipe.sop_uid.clone()?;
                let sop_class = recipe.sop_class_uid.clone().unwrap_or_default();
                Some(self.ws_open_dose(backend, study, series, sop, sop_class, &recipe.label, ctx))
            }
            TabKind::Kos => {
                let sop = recipe.sop_uid.clone()?;
                let sop_class = recipe.sop_class_uid.clone().unwrap_or_default();
                Some(self.ws_open_kos(backend, study, series, sop, sop_class, &recipe.label, ctx))
            }
            TabKind::Attribute if recipe.pdf_preview => {
                let source = DiffSource::Remote {
                    selection: DiffSelection {
                        study_uid: study,
                        series_uid: series,
                        sop_uid: recipe.sop_uid.clone()?,
                        sop_class_uid: recipe.sop_class_uid.clone().unwrap_or_default(),
                        label: recipe.label.clone(),
                    },
                    backend,
                    group: TabGroup::Unresolved,
                };
                self.open_pdf_view(source, recipe.label.clone(), ctx)
            }
            TabKind::Attribute | TabKind::Sr => {
                let sop = recipe.sop_uid.clone()?;
                let sop_class = recipe.sop_class_uid.clone().unwrap_or_default();
                Some(self.ws_open_remote_instance(
                    recipe.kind,
                    backend,
                    study,
                    series,
                    sop,
                    sop_class,
                    &recipe.label,
                    ctx,
                ))
            }
            // Not persisted by save (see workspace_ops.rs); unreachable in practice.
            _ => None,
        }
    }

    /// Push a fresh MPR tab shell and return `(tab_id, tx, ctx)` for the worker.
    fn push_mpr_shell(
        &mut self,
        dedup_series_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> (
        TabId,
        std::sync::mpsc::Sender<super::types::TaskResult>,
        egui::Context,
    ) {
        let viewer = MprViewer::new(PatientInfo::default());
        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: TabGroup::Unresolved,
            label: label.to_owned(),
            detail: None,
            content: TabContent::Mpr {
                series_uid: dedup_series_uid,
                viewer: Box::new(viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;
        (tab_id, self.task_tx.clone(), ctx.clone())
    }

    fn ws_open_series(
        &mut self,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> TabId {
        let (tab_id, tx, ctx) = self.push_mpr_shell(series_uid.clone(), label, ctx);
        std::thread::spawn(move || {
            super::series_worker::decode_series_frames(
                backend, study_uid, series_uid, tab_id, tx, ctx,
            );
        });
        tab_id
    }

    #[allow(clippy::too_many_arguments)]
    fn ws_open_rtstruct(
        &mut self,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> TabId {
        let (tab_id, tx, ctx) = self.push_mpr_shell(format!("RTSTRUCT:{sop_uid}"), label, ctx);
        std::thread::spawn(move || {
            super::rtstruct_worker::load_rtstruct_into_mpr(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                None,
                tab_id,
                tx,
                ctx,
            );
        });
        tab_id
    }

    fn ws_open_seg(
        &mut self,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> TabId {
        let (tab_id, tx, ctx) = self.push_mpr_shell(format!("SEG:{series_uid}"), label, ctx);
        std::thread::spawn(move || {
            super::seg_worker::load_seg_into_mpr(backend, study_uid, series_uid, tab_id, tx, ctx);
        });
        tab_id
    }

    #[allow(clippy::too_many_arguments)]
    fn ws_open_kos(
        &mut self,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> TabId {
        let reference_backend = self.browser_tabs[self.active_browser]
            .reference_backend
            .clone();
        let (tab_id, tx, ctx) = self.push_mpr_shell(format!("KOS:{sop_uid}"), label, ctx);
        std::thread::spawn(move || {
            super::kos_worker::load_kos_into_mpr(
                backend,
                reference_backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                tab_id,
                tx,
                ctx,
            );
        });
        tab_id
    }

    /// Rebuild one diff side. A remote side resolves its backend from the
    /// restored connections (or from the bundle, which holds every object); a
    /// local side re-opens its file — inside the bundle when the recipe carries
    /// a bundle-relative `files/` path. Returns `None` if the archive isn't
    /// connected or the file is gone.
    fn ws_build_diff_source(
        &self,
        side: &DiffSideRecipe,
        bundle: Option<&BundleCtx>,
    ) -> Option<DiffSource> {
        match side {
            DiffSideRecipe::Remote {
                connection_address,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                label,
            } => {
                let backend = match bundle {
                    Some(b) => Arc::clone(&b.backend),
                    None => self
                        .browser_tabs
                        .iter()
                        .find(|b| b.address == *connection_address)
                        .and_then(|b| b.backend.clone())?,
                };
                Some(DiffSource::Remote {
                    selection: DiffSelection {
                        study_uid: study_uid.clone(),
                        series_uid: series_uid.clone(),
                        sop_uid: sop_uid.clone(),
                        sop_class_uid: sop_class_uid.clone(),
                        label: label.clone(),
                    },
                    backend,
                    // Demographics are not part of a diff-side recipe; the diff
                    // tab's own patient comes from the tab recipe (or, failing
                    // that, from the objects once they load).
                    group: TabGroup::Unresolved,
                })
            }
            DiffSideRecipe::Local {
                path,
                sop_uid,
                label,
            } => {
                let path = resolve_local_side(path, bundle);
                path.exists().then(|| DiffSource::Local {
                    sop_uid: sop_uid.clone(),
                    path,
                    label: label.clone(),
                    group: TabGroup::Unresolved,
                })
            }
        }
    }

    /// Re-open an RTDose-only tab from UIDs: the single dose becomes the primary
    /// MPR volume via `load_dose_as_primary`. A multi-dose composite selection is
    /// not reconstructed here — the anchor dose is loaded (see workspace docs).
    #[allow(clippy::too_many_arguments)]
    fn ws_open_dose(
        &mut self,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> TabId {
        let (tab_id, tx, ctx) = self.push_mpr_shell(format!("RTDOSE:{sop_uid}"), label, ctx);
        if let Some(tab) = self.tab_by_id_mut(tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.loaded_instances.push(LoadedInstanceRef {
                label: "RTDOSE".to_owned(),
                modality: "RTDOSE".to_owned(),
                study_uid: study_uid.clone(),
                series_uid: series_uid.clone(),
                sop_uid: sop_uid.clone(),
                sop_class_uid: sop_class_uid.clone(),
            });
        }
        std::thread::spawn(move || {
            super::dose_worker::load_dose_as_primary(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                tab_id,
                tx,
                ctx,
            );
        });
        tab_id
    }

    /// Re-open a spatial-registration tab from UIDs (tree-independent variant of
    /// `open_remote_registration_view`). `load_registration` resolves the
    /// referenced series' studies from the REG object itself (`series_to_study`),
    /// so it tolerates the empty patient list passed here.
    #[allow(clippy::too_many_arguments)]
    fn ws_open_reg(
        &mut self,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> TabId {
        let mut viewer = MprViewer::new(PatientInfo::default());
        // Mirror the interactive open: record the REG identity so a later save
        // can recover it again.
        viewer.loaded_instances.push(LoadedInstanceRef {
            label: "REG".to_owned(),
            modality: "REG".to_owned(),
            study_uid: study_uid.clone(),
            series_uid: series_uid.clone(),
            sop_uid: sop_uid.clone(),
            sop_class_uid: sop_class_uid.clone(),
        });

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: TabGroup::Unresolved,
            label: label.to_owned(),
            detail: None,
            content: TabContent::Mpr {
                series_uid: series_uid.clone(),
                viewer: Box::new(viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: Some(sop_uid.clone()),
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            super::reg_worker::load_registration(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                Vec::new(),
                tab_id,
                tx,
                ctx,
            );
        });
        tab_id
    }

    /// Re-open an attribute or structured-report tab from UIDs (tree-independent
    /// variant of `open_remote_instance_view`). Builds the diff source directly
    /// and spawns the same instance fetch the interactive path uses.
    #[allow(clippy::too_many_arguments)]
    fn ws_open_remote_instance(
        &mut self,
        kind: TabKind,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> TabId {
        let selection = DiffSelection {
            study_uid: study_uid.clone(),
            series_uid: series_uid.clone(),
            sop_uid: sop_uid.clone(),
            sop_class_uid: sop_class_uid.clone(),
            label: label.to_owned(),
        };
        let diff_source = DiffSource::Remote {
            selection,
            backend: backend.clone(),
            group: TabGroup::Unresolved,
        };

        let content = if kind == TabKind::Sr {
            TabContent::StructuredReport {
                sop_uid: sop_uid.clone(),
                diff_source,
                viewer: SrViewer::default(),
                loading: true,
            }
        } else {
            TabContent::Attribute {
                sop_uid: sop_uid.clone(),
                path: std::path::PathBuf::new(),
                diff_source,
                // Modality is unknown here; the SOP Class UID alone drives the
                // specialized-view detection for REG / SR / RTPLAN.
                specialized_view: SpecializedViewAction::for_instance("", &sop_class_uid),
                viewer: Box::new(AttributeEditorDialog::default()),
                loading: true,
                // A restored tab is read-only; reopening it from a folder
                // connection's tree makes it editable.
                edit: None,
            }
        };
        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: TabGroup::Unresolved,
            label: label.to_owned(),
            detail: None,
            content,
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let (result, raw) = super::tree_actions::retrieve_for_view(
                &*backend,
                &study_uid,
                &series_uid,
                &sop_uid,
                &sop_class_uid,
            );
            let _ = tx.send(TaskResult::InstanceFileReady {
                series_desc: String::new(),
                inst_num: String::new(),
                tab_id,
                result,
                edit_path: None,
                raw,
            });
            ctx.request_repaint();
        });
        tab_id
    }
}
