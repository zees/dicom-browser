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
use crate::ui::mpr_viewer::{MprViewer, PatientInfo};
use crate::ui::sr_viewer::SrViewer;
use crate::workspace::{MprState, TabKind, Workspace};

use super::DicomBrowserApp;
use super::browser_tab::BrowserTab;
use super::types::{
    DiffSelection, DiffSource, SpecializedViewAction, TabContent, TaskResult, ViewerTab,
};

/// How a loaded workspace interacts with the current session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RestoreMode {
    /// Close current connections and viewer tabs first, then restore.
    Replace,
    /// Keep the current session and add the workspace's connections/tabs.
    Merge,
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
        for conn in &ws.connections {
            if !self
                .address_bar
                .history
                .iter()
                .any(|c| c.address() == conn.address())
            {
                self.address_bar.history.push(conn.clone());
            }
            self.attach_connection(conn.clone());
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

        // Re-open each viewer tab against its archive.
        let mut restored = 0usize;
        for recipe in &ws.tabs {
            let Some(browser_idx) = self
                .browser_tabs
                .iter()
                .position(|b| b.address == recipe.connection_address)
            else {
                skipped.push(format!("{} (connection not available)", recipe.label));
                continue;
            };
            let Some(backend) = self.browser_tabs[browser_idx].backend.clone() else {
                skipped.push(format!("{} (archive not connected)", recipe.label));
                continue;
            };
            self.active_browser = browser_idx;

            let tab_idx = match self.open_recipe(recipe, backend, ctx) {
                Some(idx) => idx,
                None => {
                    skipped.push(format!("{} (missing identifiers)", recipe.label));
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

    /// Ensure a connected browser tab exists for `conn`, returning its index.
    /// Reuses a tab already on the same address (Merge mode).
    fn attach_connection(&mut self, conn: Connection) -> usize {
        if let Some(idx) = self
            .browser_tabs
            .iter()
            .position(|b| b.address == conn.address())
        {
            return idx;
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
        self.browser_tabs.len() - 1
    }

    /// Open a viewer tab for one recipe, spawning its worker. Returns the new
    /// tab index, or `None` when required UIDs are missing.
    fn open_recipe(
        &mut self,
        recipe: &crate::workspace::TabRecipe,
        backend: Arc<dyn DicomBackend>,
        ctx: &egui::Context,
    ) -> Option<usize> {
        let study = recipe.study_uid.clone().unwrap_or_default();
        let series = recipe.series_uid.clone()?;
        match recipe.kind {
            TabKind::Series => {
                Some(self.ws_open_series(backend, study, series, &recipe.label, ctx))
            }
            TabKind::Rtstruct => {
                let sop = recipe.sop_uid.clone()?;
                let sop_class = recipe.sop_class_uid.clone().unwrap_or_default();
                Some(self.ws_open_rtstruct(backend, study, series, sop, sop_class, &recipe.label, ctx))
            }
            TabKind::Seg => Some(self.ws_open_seg(backend, study, series, &recipe.label, ctx)),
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
    ) -> (usize, std::sync::mpsc::Sender<super::types::TaskResult>, egui::Context) {
        let viewer = MprViewer::new(PatientInfo::default());
        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            origin_address: self.active_origin_address(),
            label: label.to_owned(),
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
            super::series_worker::decode_series_frames(backend, study_uid, series_uid, tab_idx, tx, ctx);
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
        let reference_backend = self.browser_tabs[self.active_browser].reference_backend.clone();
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
            label: label.to_owned(),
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
