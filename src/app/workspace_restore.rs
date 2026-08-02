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

use std::sync::Arc;

use crate::backend::DicomBackend;
use crate::config::Connection;
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::mpr_viewer::{LoadedInstanceRef, MprViewer, PatientInfo};
use crate::ui::sr_viewer::SrViewer;
use crate::workspace::{DiffSideRecipe, MprState, TabKind, Workspace};

use super::DicomBrowserApp;
use super::browser_tab::BrowserTab;
use super::tree_actions::patient_info_from_tag;
use super::types::{
    DiffSelection, DiffSource, PatientTag, SpecializedViewAction, TabContent, TabGroup, TaskResult,
    ViewerTab,
};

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
}

impl RestoreReport {
    pub fn summary(&self) -> String {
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
    pub(super) fn apply_pending_workspace_mpr(&mut self, tab_idx: usize, structures_ready: bool) {
        let Some(pending) = self.pending_workspace_mpr.get(&tab_idx) else {
            return;
        };
        let remove = structures_ready || !pending.wait_for_structures;
        // Clone the settings so the map borrow ends before touching the tab.
        let state = pending.state.clone();
        if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.apply_state(&state);
        }
        if remove {
            self.pending_workspace_mpr.remove(&tab_idx);
        }
    }

    /// Restore a workspace into the running app.
    pub(super) fn restore_workspace(
        &mut self,
        ws: Workspace,
        mode: RestoreMode,
        ctx: &egui::Context,
    ) -> RestoreReport {
        if mode == RestoreMode::Replace {
            // Drop all viewer tabs and their pending state.
            self.instance_tabs.clear();
            self.active_tab = 0;
            self.pending_workspace_mpr.clear();
            self.frame_inbox.clear();
            self.pending_done.clear();
            // Shut down and drop every browser connection.
            for bt in &mut self.browser_tabs {
                bt.shutdown();
            }
            self.browser_tabs.clear();
        }

        // Make the workspace connections resolvable and persisted, then attach a
        // browser tab per connection (reusing an existing tab in Merge mode).
        let mut skipped = Vec::new();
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

        // Re-open each viewer tab. `open_recipe` resolves the archive(s) itself
        // (a diff can reference two connections, or none if both sides are local
        // files), so it — not this loop — decides restorability.
        let mut restored = 0usize;
        for recipe in &ws.tabs {
            let tab_idx = match self.open_recipe(recipe, ctx) {
                Some(idx) => idx,
                None => {
                    skipped.push(format!(
                        "{} (archive offline or source missing)",
                        recipe.label
                    ));
                    continue;
                }
            };
            if let Some(state) = &recipe.mpr {
                self.pending_workspace_mpr.insert(
                    tab_idx,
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

        self.persist_address_history();
        RestoreReport { restored, skipped }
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
        let built = crate::backend::build_backend(conn.clone());
        bt.reference_backend = built.reference;
        bt.delete_backend = built.delete;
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
    /// the patient the workspace recorded. Returns the new tab index, or `None`
    /// when the archive isn't connected or a source is gone.
    fn open_recipe(
        &mut self,
        recipe: &crate::workspace::TabRecipe,
        ctx: &egui::Context,
    ) -> Option<usize> {
        let tab_idx = self.open_recipe_kind(recipe, ctx)?;
        // Workspaces written before demographics were saved (and tabs that had
        // none) leave the tab `Unresolved`; it is re-homed when its object
        // arrives.
        if let Some(tag) = recipe_patient(recipe)
            && let Some(tab) = self.instance_tabs.get_mut(tab_idx)
        {
            // Seed the MPR patient pane too — a restored viewer would otherwise
            // show empty demographics until the user re-opens the series.
            if let TabContent::Mpr { viewer, .. } = &mut tab.content {
                viewer.patient = patient_info_from_tag(&tag);
            }
            tab.group = TabGroup::of(tag);
        }
        Some(tab_idx)
    }

    fn open_recipe_kind(
        &mut self,
        recipe: &crate::workspace::TabRecipe,
        ctx: &egui::Context,
    ) -> Option<usize> {
        // Diff tabs carry two independent sources (each remote or a local file),
        // possibly from different connections, so they resolve their own sources.
        if recipe.kind == TabKind::Diff {
            let diff = recipe.diff.as_ref()?;
            let left = self.ws_build_diff_source(&diff.left)?;
            let right = self.ws_build_diff_source(&diff.right)?;
            // Adopt a remote side's connection as the active browser so the tab's
            // origin is recorded (harmless for a local-only diff).
            for side in [&diff.left, &diff.right] {
                if let DiffSideRecipe::Remote {
                    connection_address, ..
                } = side
                {
                    self.activate_connection(connection_address);
                    break;
                }
            }
            let tab_idx = self.instance_tabs.len();
            self.open_diff_between(left, right, ctx);
            return Some(tab_idx);
        }

        // FHIR resource tabs are keyed only by study UID (no series).
        if recipe.kind == TabKind::FhirResource {
            let study_uid = recipe.study_uid.clone()?;
            self.activate_connection(&recipe.connection_address)?;
            let tab_idx = self.instance_tabs.len();
            self.open_fhir_imaging_study(ctx, study_uid, TabGroup::Unresolved);
            return Some(tab_idx);
        }

        let backend = self.activate_connection(&recipe.connection_address)?;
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

    /// Push a fresh MPR tab shell and return `(tab_idx, tx, ctx)` for the worker.
    fn push_mpr_shell(
        &mut self,
        dedup_series_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> (
        usize,
        std::sync::mpsc::Sender<super::types::TaskResult>,
        egui::Context,
    ) {
        let viewer = MprViewer::new(PatientInfo::default());
        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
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
        (tab_idx, self.task_tx.clone(), ctx.clone())
    }

    fn ws_open_series(
        &mut self,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> usize {
        let (tab_idx, tx, ctx) = self.push_mpr_shell(series_uid.clone(), label, ctx);
        std::thread::spawn(move || {
            super::series_worker::decode_series_frames(
                backend, study_uid, series_uid, tab_idx, tx, ctx,
            );
        });
        tab_idx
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
    ) -> usize {
        let (tab_idx, tx, ctx) = self.push_mpr_shell(format!("RTSTRUCT:{sop_uid}"), label, ctx);
        std::thread::spawn(move || {
            super::rtstruct_worker::load_rtstruct_into_mpr(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                tab_idx,
                tx,
                ctx,
            );
        });
        tab_idx
    }

    fn ws_open_seg(
        &mut self,
        backend: Arc<dyn DicomBackend>,
        study_uid: String,
        series_uid: String,
        label: &str,
        ctx: &egui::Context,
    ) -> usize {
        let (tab_idx, tx, ctx) = self.push_mpr_shell(format!("SEG:{series_uid}"), label, ctx);
        std::thread::spawn(move || {
            super::seg_worker::load_seg_into_mpr(backend, study_uid, series_uid, tab_idx, tx, ctx);
        });
        tab_idx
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
    ) -> usize {
        let reference_backend = self.browser_tabs[self.active_browser]
            .reference_backend
            .clone();
        let (tab_idx, tx, ctx) = self.push_mpr_shell(format!("KOS:{sop_uid}"), label, ctx);
        std::thread::spawn(move || {
            super::kos_worker::load_kos_into_mpr(
                backend,
                reference_backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                tab_idx,
                tx,
                ctx,
            );
        });
        tab_idx
    }

    /// Rebuild one diff side. A remote side resolves its backend from the
    /// restored connections; a local side re-opens its file if it still exists.
    /// Returns `None` if the archive isn't connected or the file is gone.
    fn ws_build_diff_source(&self, side: &DiffSideRecipe) -> Option<DiffSource> {
        match side {
            DiffSideRecipe::Remote {
                connection_address,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                label,
            } => {
                let backend = self
                    .browser_tabs
                    .iter()
                    .find(|b| b.address == *connection_address)
                    .and_then(|b| b.backend.clone())?;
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
                let path = std::path::PathBuf::from(path);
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
    ) -> usize {
        let (tab_idx, tx, ctx) = self.push_mpr_shell(format!("RTDOSE:{sop_uid}"), label, ctx);
        if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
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
                tab_idx,
                tx,
                ctx,
            );
        });
        tab_idx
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
    ) -> usize {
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

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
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
                tab_idx,
                tx,
                ctx,
            );
        });
        tab_idx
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
    ) -> usize {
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

        let tab_idx = self.instance_tabs.len();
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
            }
        };
        self.instance_tabs.push(ViewerTab {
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
            let result =
                backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid);
            let _ = tx.send(TaskResult::InstanceFileReady {
                series_desc: String::new(),
                inst_num: String::new(),
                tab_idx,
                result,
            });
            ctx.request_repaint();
        });
        tab_idx
    }
}
