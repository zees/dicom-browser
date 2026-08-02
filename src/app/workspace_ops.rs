//! Workspace save: gather the live session (connected archives + open viewer
//! tabs + per-viewer settings) into a serializable [`Workspace`] recipe.
//!
//! Load/restore lives in `workspace_restore.rs`. This half only *reads* the app
//! state, so it stays a pure snapshot with no side effects.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ui::mpr_viewer::MprViewer;
use crate::workspace::{DiffRecipe, DiffSideRecipe, PatientRecipe, TabKind, TabRecipe, Workspace};

use super::DicomBrowserApp;
use super::types::{DiffSource, TabContent, ViewerTab};
use super::workspace_restore::RestoreMode;

/// Prefixes stored in the MPR tab's `series_uid` dedup key to distinguish the
/// specialized viewers (see `tree_actions/viewer_open.rs`).
const RTSTRUCT_PREFIX: &str = "RTSTRUCT:";
const SEG_PREFIX: &str = "SEG:";
const KOS_PREFIX: &str = "KOS:";
const RTDOSE_PREFIX: &str = "RTDOSE:";

impl DicomBrowserApp {
    /// Build a workspace snapshot with the given header. Captures every
    /// connected browser tab's connection and every reconstructable viewer tab.
    pub(super) fn gather_workspace(&self, name: String, description: Option<String>) -> Workspace {
        let mut ws = Workspace::new_header(name, description);

        // Connections, in browser-tab order, de-duplicated by address.
        for bt in &self.browser_tabs {
            if let Some(conn) = &bt.connection
                && !ws.connections.iter().any(|c| c.address() == conn.address())
            {
                ws.connections.push(conn.clone());
            }
        }

        // Viewer tabs → recipes (unreconstructable / transient tabs are skipped).
        let mut active_recipe_idx = None;
        for (i, tab) in self.instance_tabs.iter().enumerate() {
            if let Some(recipe) = self.tab_to_recipe(tab) {
                if i == self.active_tab {
                    active_recipe_idx = Some(ws.tabs.len());
                }
                ws.tabs.push(recipe);
            }
        }
        ws.active_tab = active_recipe_idx;
        ws.show_browser = self.show_browser;
        ws.show_viewer = self.show_viewer;
        ws
    }

    /// Open the Save-Workspace dialog, pre-filling a suggested name.
    pub(super) fn open_save_workspace_dialog(&mut self) {
        if self.workspace_save_name.trim().is_empty() {
            self.workspace_save_name = chrono::Local::now()
                .format("Workspace %Y-%m-%d")
                .to_string();
        }
        self.show_workspace_save = true;
    }

    /// Gather and write the current session to a workspace file, using the name
    /// and description entered in the Save dialog.
    pub(super) fn commit_save_workspace(&mut self) {
        let name = self.workspace_save_name.trim().to_owned();
        if name.is_empty() {
            self.status = "Workspace name is required".to_owned();
            return;
        }
        let desc = {
            let d = self.workspace_save_description.trim();
            (!d.is_empty()).then(|| d.to_owned())
        };
        let ws = self.gather_workspace(name.clone(), desc);
        match crate::workspace::save(&ws) {
            Ok(path) => {
                self.record_recent_workspace(&path, &ws);
                self.status = format!("Workspace '{}' saved ({} tab(s))", name, ws.tabs.len());
                self.show_workspace_save = false;
            }
            Err(e) => self.status = format!("Failed to save workspace: {e}"),
        }
    }

    /// Parse a workspace file and stage it for the Replace-vs-Merge prompt.
    pub(super) fn begin_load_workspace(&mut self, path: PathBuf) {
        match crate::workspace::load_from_path(&path) {
            Ok(ws) => self.workspace_load_pending = Some((path, ws)),
            Err(e) => self.status = format!("Failed to load workspace: {e}"),
        }
    }

    /// Apply the staged workspace with the chosen mode and record it as recent.
    pub(super) fn finish_load_workspace(&mut self, mode: RestoreMode, ctx: &egui::Context) {
        let Some((path, ws)) = self.workspace_load_pending.take() else {
            return;
        };
        self.record_recent_workspace(&path, &ws);
        let report = self.restore_workspace(ws, mode, ctx);
        self.status = report.summary();
    }

    /// Persist a workspace to the front of the recent list (in AppSettings) and
    /// refresh the in-memory copy that drives the menu.
    fn record_recent_workspace(&mut self, path: &Path, ws: &Workspace) {
        let entry = crate::config::RecentWorkspace {
            path: path.to_string_lossy().into_owned(),
            name: ws.name.clone(),
            saved: ws.saved.clone(),
        };
        let mut settings = crate::config::AppSettings::load_or_default();
        settings.record_recent_workspace(entry);
        if let Err(e) = settings.save() {
            log::warn!("[WORKSPACE] failed to persist recent list: {e}");
        }
        self.recent_workspaces = settings.recent_workspaces;
    }

    /// Map one viewer tab to a recipe, or `None` if it cannot be reconstructed
    /// from an archive (local-file tabs, transient operation tabs, tabs whose
    /// identity UIDs are unknown).
    fn tab_to_recipe(&self, tab: &ViewerTab) -> Option<TabRecipe> {
        let mut recipe = self.tab_to_recipe_kind(tab)?;
        // Filed once here rather than in every branch below: the patient is a
        // property of the tab, not of the kind of object it shows.
        recipe.patient = tab.group.patient().map(|p| PatientRecipe {
            id: p.id.clone(),
            name: p.name.clone(),
            birth_date: p.birth_date.clone(),
            sex: p.sex.clone(),
        });
        Some(recipe)
    }

    fn tab_to_recipe_kind(&self, tab: &ViewerTab) -> Option<TabRecipe> {
        let origin = tab.origin_address.clone();
        match &tab.content {
            TabContent::Mpr {
                series_uid,
                viewer,
                reg_sop_uid,
                ..
            } => self.mpr_recipe(
                origin,
                series_uid,
                reg_sop_uid.as_deref(),
                viewer,
                &tab.label,
            ),

            TabContent::Attribute { diff_source, .. } => {
                remote_recipe(origin, TabKind::Attribute, diff_source, &tab.label)
            }

            TabContent::StructuredReport { diff_source, .. } => {
                remote_recipe(origin, TabKind::Sr, diff_source, &tab.label)
            }

            TabContent::FhirResource { study_uid, .. } => Some(TabRecipe {
                connection_address: origin,
                kind: TabKind::FhirResource,
                study_uid: Some(study_uid.clone()),
                series_uid: None,
                sop_uid: None,
                sop_class_uid: None,
                reg_sop_uid: None,
                label: tab.label.clone(),
                mpr: None,
                diff: None,
                patient: None,
            }),

            TabContent::Diff { left, right, .. } => {
                let left = self.diff_side_recipe(left);
                let right = self.diff_side_recipe(right);
                // The tab-level address is only a hint; the diff sides carry the
                // real per-side origins. Use the first remote side's address.
                let connection_address = [&left, &right]
                    .into_iter()
                    .find_map(|s| match s {
                        DiffSideRecipe::Remote {
                            connection_address, ..
                        } => Some(connection_address.clone()),
                        DiffSideRecipe::Local { .. } => None,
                    })
                    .unwrap_or_default();
                Some(TabRecipe {
                    connection_address,
                    kind: TabKind::Diff,
                    study_uid: None,
                    series_uid: None,
                    sop_uid: None,
                    sop_class_uid: None,
                    reg_sop_uid: None,
                    label: tab.label.clone(),
                    mpr: None,
                    diff: Some(DiffRecipe { left, right }),
                    patient: None,
                })
            }

            // Kinds not persisted, so a saved workspace never lists a tab that
            // load cannot rebuild: the transient operation tabs (extract / zip /
            // delete) plus the FHIR-notifications singleton.
            _ => None,
        }
    }

    /// Map one diff side to a serializable recipe. A remote side's archive
    /// address is recovered by matching its backend handle against the open
    /// browser tabs; a local side keeps its file path.
    fn diff_side_recipe(&self, source: &DiffSource) -> DiffSideRecipe {
        match source {
            DiffSource::Remote {
                selection, backend, ..
            } => {
                let connection_address = self
                    .browser_tabs
                    .iter()
                    .find(|b| {
                        b.backend
                            .as_ref()
                            .is_some_and(|bb| Arc::ptr_eq(bb, backend))
                    })
                    .map(|b| b.address.clone())
                    .unwrap_or_default();
                DiffSideRecipe::Remote {
                    connection_address,
                    study_uid: selection.study_uid.clone(),
                    series_uid: selection.series_uid.clone(),
                    sop_uid: selection.sop_uid.clone(),
                    sop_class_uid: selection.sop_class_uid.clone(),
                    label: selection.label.clone(),
                }
            }
            DiffSource::Local {
                sop_uid,
                path,
                label,
                ..
            } => DiffSideRecipe::Local {
                path: path.to_string_lossy().into_owned(),
                sop_uid: sop_uid.clone(),
                label: label.clone(),
            },
        }
    }

    /// Build a recipe for one of the MPR-backed viewer kinds, recovering the
    /// study / sop-class UIDs from the viewer's loaded-instance provenance
    /// (which the plain tab does not itself retain).
    fn mpr_recipe(
        &self,
        origin: String,
        series_uid_key: &str,
        reg_sop_uid: Option<&str>,
        viewer: &MprViewer,
        label: &str,
    ) -> Option<TabRecipe> {
        // Determine the kind and the primary object's identifying UID from the
        // prefixed dedup key (or the REG sop uid).
        let (kind, match_sop, match_series): (TabKind, Option<&str>, Option<&str>) =
            if let Some(reg) = reg_sop_uid {
                (TabKind::Reg, Some(reg), None)
            } else if let Some(sop) = series_uid_key.strip_prefix(RTSTRUCT_PREFIX) {
                (TabKind::Rtstruct, Some(sop), None)
            } else if let Some(series) = series_uid_key.strip_prefix(SEG_PREFIX) {
                (TabKind::Seg, None, Some(series))
            } else if let Some(sop) = series_uid_key.strip_prefix(KOS_PREFIX) {
                (TabKind::Kos, Some(sop), None)
            } else if let Some(sop) = series_uid_key.strip_prefix(RTDOSE_PREFIX) {
                (TabKind::RtDose, Some(sop), None)
            } else {
                (TabKind::Series, None, Some(series_uid_key))
            };

        // Recover the full identity from the loaded-instance provenance.
        let provenance = viewer
            .loaded_instances
            .iter()
            .chain(viewer.native_instance_ref.iter())
            .find(|inst| {
                match_sop.is_some_and(|s| inst.sop_uid == s)
                    || match_series.is_some_and(|s| inst.series_uid == s)
            });

        let (study_uid, series_uid, sop_uid, sop_class_uid) = match provenance {
            Some(inst) => (
                Some(inst.study_uid.clone()),
                Some(inst.series_uid.clone()),
                Some(inst.sop_uid.clone()),
                Some(inst.sop_class_uid.clone()),
            ),
            None => {
                // Fall back to whatever the key carried; study/sop-class stay
                // unknown and will be re-resolved on load.
                let series = match_series.map(str::to_owned);
                (None, series, match_sop.map(str::to_owned), None)
            }
        };

        // A tab we cannot tie to any archive object is not restorable.
        if origin.is_empty() && study_uid.is_none() && series_uid.is_none() {
            log::debug!("[WORKSPACE] skipping unrestorable MPR tab '{label}'");
            return None;
        }

        Some(TabRecipe {
            connection_address: origin,
            kind,
            study_uid,
            series_uid,
            sop_uid,
            sop_class_uid,
            reg_sop_uid: reg_sop_uid.map(str::to_owned),
            label: label.to_owned(),
            mpr: Some(viewer.capture_state()),
            diff: None,
            patient: None,
        })
    }
}

/// Build a recipe for a remote (archive-backed) attribute or SR tab from its
/// diff-source selection. Local-file sources cannot be restored from an archive
/// and are skipped.
fn remote_recipe(
    origin: String,
    kind: TabKind,
    diff_source: &DiffSource,
    label: &str,
) -> Option<TabRecipe> {
    match diff_source {
        DiffSource::Remote { selection, .. } => Some(TabRecipe {
            connection_address: origin,
            kind,
            study_uid: Some(selection.study_uid.clone()),
            series_uid: Some(selection.series_uid.clone()),
            sop_uid: Some(selection.sop_uid.clone()),
            sop_class_uid: Some(selection.sop_class_uid.clone()),
            reg_sop_uid: None,
            label: label.to_owned(),
            mpr: None,
            diff: None,
            patient: None,
        }),
        DiffSource::Local { .. } => None,
    }
}
