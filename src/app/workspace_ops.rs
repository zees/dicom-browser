//! Workspace save: gather the live session (connected archives + open viewer
//! tabs + per-viewer settings) into a serializable [`Workspace`] recipe.
//!
//! Load/restore lives in `workspace_restore.rs`. This half only *reads* the app
//! state, so it stays a pure snapshot with no side effects.

use super::spawn::spawn_task;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ui::mpr_viewer::MprViewer;
use crate::workspace::{DiffRecipe, DiffSideRecipe, PatientRecipe, TabKind, TabRecipe, Workspace};

use super::DicomBrowserApp;
use super::types::{DiffSource, TabContent, TabGroup, TaskResult, ViewerTab};
use super::workspace_export::{BUNDLE_RECIPE, DWZ_EXT};
use super::workspace_restore::{RestoreMode, RestoreSource};

/// Whether a viewer tab falls inside an export scope. `None` is the whole
/// session, which keeps everything; a patient scope keeps only that patient's
/// tabs — a cross-patient diff (`Misc`) and a tab still `Unresolved` belong to
/// no patient and drop out.
fn in_scope(tab_group: &TabGroup, scope: Option<&TabGroup>) -> bool {
    scope.is_none_or(|s| tab_group.same_tab(s))
}

/// Where the focused tab lands after filtering: its position among the kept
/// source indices, or `None` when the focused tab was itself dropped.
fn active_position(kept: &[usize], active: usize) -> Option<usize> {
    kept.iter().position(|&i| i == active)
}

/// Whether a path names a self-contained workspace archive rather than a plain
/// JSON recipe.
pub(super) fn is_bundle_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(DWZ_EXT))
}

/// Extract a `.dwz` to a temp directory and parse the recipe it carries. The
/// guard keeps the extraction alive; dropping it removes the directory.
fn extract_workspace_bundle(
    path: &Path,
) -> Result<(Arc<super::TempDirGuard>, Box<Workspace>), String> {
    let guard = crate::app::zip_extract::extract_zip_to_temp(path)?;
    let recipe = guard.path.join(BUNDLE_RECIPE);
    if !recipe.is_file() {
        return Err(format!("{BUNDLE_RECIPE} is missing from the archive"));
    }
    let ws = crate::workspace::load_from_path(&recipe).map_err(|e| e.to_string())?;
    Ok((Arc::new(guard), Box::new(ws)))
}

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
        self.gather_workspace_for(name, description, None)
    }

    /// [`gather_workspace`](Self::gather_workspace), optionally narrowed to one
    /// patient tab: with `group` set, only viewer tabs filed under that patient
    /// are captured and `active_tab` is re-mapped onto the kept subset. Used by
    /// the per-patient `.dwz` export; the whole-session paths pass `None`.
    pub(super) fn gather_workspace_for(
        &self,
        name: String,
        description: Option<String>,
        group: Option<&TabGroup>,
    ) -> Workspace {
        let mut ws = Workspace::new_header(name, description);

        // Connections, in browser-tab order, de-duplicated by address.
        for bt in &self.browser_tabs {
            if let Some(conn) = &bt.connection
                && !ws.connections.iter().any(|c| c.address() == conn.address())
            {
                ws.connections.push(conn.clone());
            }
        }

        // Viewer tabs → recipes (out-of-scope, unreconstructable and transient
        // tabs are skipped), keeping each recipe's source index so the focused
        // tab can be re-mapped onto what survived.
        let kept: Vec<(usize, TabRecipe)> = self
            .instance_tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| in_scope(&tab.group, group))
            .filter_map(|(i, tab)| Some((i, self.tab_to_recipe(tab)?)))
            .collect();
        let sources: Vec<usize> = kept.iter().map(|(i, _)| *i).collect();
        ws.active_tab = active_position(&sources, self.active_tab);
        ws.tabs = kept.into_iter().map(|(_, recipe)| recipe).collect();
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

    /// Stage a workspace file for the Replace-vs-Merge prompt. A `.dwz` is a
    /// self-contained archive, so it is extracted on a background thread first
    /// and staged when [`on_workspace_bundle_ready`](Self::on_workspace_bundle_ready)
    /// gets the result; a `.json` recipe is parsed here and staged at once.
    pub(super) fn begin_load_workspace(&mut self, path: PathBuf) {
        if is_bundle_path(&path) {
            self.begin_load_workspace_bundle(path);
            return;
        }
        match crate::workspace::load_from_path(&path) {
            Ok(ws) => {
                self.workspace_load_bundle = None;
                self.workspace_load_pending = Some((path, ws));
            }
            Err(e) => self.status = format!("Failed to load workspace: {e}"),
        }
    }

    /// Extract a `.dwz` and read its recipe off a background thread — a bundle
    /// holds the whole dataset, so neither belongs on the UI thread.
    fn begin_load_workspace_bundle(&mut self, path: PathBuf) {
        self.status = format!("Extracting {}…", path.display());
        spawn_task("workspace-bundle", self.worker(), move || {
            let result = extract_workspace_bundle(&path);
            TaskResult::WorkspaceBundleReady { path, result }
        });
    }

    /// Stage an extracted `.dwz` for the Replace-vs-Merge prompt.
    pub(super) fn on_workspace_bundle_ready(
        &mut self,
        path: PathBuf,
        result: Result<(Arc<super::TempDirGuard>, Box<Workspace>), String>,
    ) {
        match result {
            Ok((guard, ws)) => {
                self.workspace_load_bundle = Some(guard);
                self.workspace_load_pending = Some((path, *ws));
            }
            Err(e) => self.status = format!("Failed to load workspace bundle: {e}"),
        }
    }

    /// Apply the staged workspace with the chosen mode and record it as recent.
    pub(super) fn finish_load_workspace(&mut self, mode: RestoreMode) {
        let Some((path, ws)) = self.workspace_load_pending.take() else {
            return;
        };
        let source = match self.workspace_load_bundle.take() {
            Some(guard) => RestoreSource::Bundle(guard),
            None => RestoreSource::Recipe,
        };
        self.record_recent_workspace(&path, &ws);
        let report = self.restore_workspace(ws, mode, source);
        self.status = report.summary();
    }

    /// Discard a staged workspace (the user cancelled the prompt), dropping any
    /// extraction with it.
    pub(super) fn cancel_load_workspace(&mut self) {
        self.workspace_load_pending = None;
        self.workspace_load_bundle = None;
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
            // A phantom lives only in memory; restoring it from its recipe is
            // plan-58 P8.
            TabContent::Mpr { series_uid, .. }
                if series_uid.starts_with(super::phantom_worker::PHANTOM_TAB_PREFIX) =>
            {
                log::debug!("[WORKSPACE] skipping phantom tab '{}'", tab.label);
                None
            }
            // A MetaImage volume is in memory only, with no archive identity
            // to restore it from (plan-79 §9 O5).
            TabContent::Mpr { series_uid, .. }
                if series_uid.starts_with(super::metaimage_worker::METAIMAGE_TAB_PREFIX) =>
            {
                log::debug!("[WORKSPACE] skipping MetaImage tab '{}'", tab.label);
                None
            }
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

            // Saved as a plain series: re-opening replays the same worker, and
            // detection converts the tab to radial again. There is no captured
            // MprState because a radial tab has no MPR settings.
            TabContent::Radial {
                series_uid,
                provenance,
                ..
            } => {
                let inst = provenance.as_ref();
                if origin.is_empty() && inst.is_none() {
                    log::debug!(
                        "[WORKSPACE] skipping unrestorable radial tab '{}'",
                        tab.label
                    );
                    return None;
                }
                Some(TabRecipe {
                    connection_address: origin,
                    kind: TabKind::Series,
                    study_uid: inst.map(|i| i.instance.study_uid.clone()),
                    series_uid: Some(
                        inst.map(|i| i.instance.series_uid.clone())
                            .unwrap_or_else(|| series_uid.clone()),
                    ),
                    sop_uid: inst.map(|i| i.instance.sop_uid.clone()),
                    sop_class_uid: inst.map(|i| i.instance.sop_class_uid.clone()),
                    reg_sop_uid: None,
                    label: tab.label.clone(),
                    mpr: None,
                    diff: None,
                    patient: None,
                    pdf_preview: false,
                    rt_images: None,
                })
            }

            // A series recipe that names its viewer: restoring it opens the
            // RT Image set viewer again, with the saved selection, sort and
            // field toggle (plan-87 §6).
            TabContent::RtImages {
                series_uid,
                study_uid,
                viewer,
            } => {
                if origin.is_empty() {
                    log::debug!(
                        "[WORKSPACE] skipping RT Image tab '{}' with no archive",
                        tab.label
                    );
                    return None;
                }
                Some(TabRecipe {
                    connection_address: origin,
                    kind: TabKind::Series,
                    study_uid: Some(study_uid.clone()),
                    series_uid: Some(series_uid.clone()),
                    sop_uid: None,
                    sop_class_uid: None,
                    reg_sop_uid: None,
                    label: tab.label.clone(),
                    mpr: None,
                    diff: None,
                    patient: None,
                    pdf_preview: false,
                    rt_images: Some(viewer.capture_state()),
                })
            }

            TabContent::Attribute { diff_source, .. } => {
                remote_recipe(origin, TabKind::Attribute, diff_source, &tab.label)
            }

            TabContent::StructuredReport { diff_source, .. } => {
                remote_recipe(origin, TabKind::Sr, diff_source, &tab.label)
            }

            TabContent::EncapsulatedPdf { diff_source, .. } => {
                remote_recipe(origin, TabKind::Attribute, diff_source, &tab.label).map(|r| {
                    TabRecipe {
                        pdf_preview: true,
                        ..r
                    }
                })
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
                pdf_preview: false,
                rt_images: None,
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
                    pdf_preview: false,
                    rt_images: None,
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
                    study_uid: selection.instance.study_uid.clone(),
                    series_uid: selection.instance.series_uid.clone(),
                    sop_uid: selection.instance.sop_uid.clone(),
                    sop_class_uid: selection.instance.sop_class_uid.clone(),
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
                match_sop.is_some_and(|s| inst.instance.sop_uid == s)
                    || match_series.is_some_and(|s| inst.instance.series_uid == s)
            })
            .map(|inst| &inst.instance);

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
            pdf_preview: false,
            rt_images: None,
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
            study_uid: Some(selection.instance.study_uid.clone()),
            series_uid: Some(selection.instance.series_uid.clone()),
            sop_uid: Some(selection.instance.sop_uid.clone()),
            sop_class_uid: Some(selection.instance.sop_class_uid.clone()),
            reg_sop_uid: None,
            label: label.to_owned(),
            mpr: None,
            diff: None,
            patient: None,
            pdf_preview: false,
            rt_images: None,
        }),
        DiffSource::Local { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::types::PatientTag;
    use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip};

    fn patient(id: &str, name: &str) -> TabGroup {
        TabGroup::of(PatientTag {
            id: id.to_owned(),
            name: name.to_owned(),
            birth_date: String::new(),
            sex: String::new(),
        })
    }

    /// A patient-scoped export keeps only that patient's tabs — a cross-patient
    /// diff and an unresolved tab are not "one patient" and drop out.
    #[test]
    fn patient_scope_keeps_only_that_patients_tabs() {
        let p1 = patient("P1", "DOE^JANE");
        let groups = [
            patient("P1", "DOE^JANE"),
            TabGroup::Misc,
            patient("P2", "ROE^RICHARD"),
            patient("P1", " DOE^JANE "),
            TabGroup::Unresolved,
        ];
        let kept: Vec<usize> = groups
            .iter()
            .enumerate()
            .filter(|(_, g)| in_scope(g, Some(&p1)))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(kept, vec![0, 3]);

        // No scope keeps everything.
        assert!(groups.iter().all(|g| in_scope(g, None)));
    }

    /// The focused tab is re-mapped onto the filtered list, and reported as
    /// absent when the scope dropped it.
    #[test]
    fn active_tab_is_remapped_onto_the_kept_subset() {
        let kept = [0usize, 3, 4];
        assert_eq!(active_position(&kept, 0), Some(0));
        assert_eq!(active_position(&kept, 3), Some(1));
        assert_eq!(active_position(&kept, 4), Some(2));
        // Focused tab was filtered out, or there are no tabs at all.
        assert_eq!(active_position(&kept, 2), None);
        assert_eq!(active_position(&[], 0), None);
    }

    /// `.dwz` round-trip: write the archive layout the exporter produces, then
    /// re-open it the way Load does and confirm the recipe parses and the
    /// bundled instance is where the filesystem backend will index it.
    #[test]
    fn dwz_round_trips_recipe_and_bundled_instance() {
        let dir = std::env::temp_dir().join(format!("dwz_rt_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // Sources: one recipe + one stand-in instance.
        let sop = "1.2.840.113619.2.55.3.1";
        let mut ws = Workspace::new_header("Bundle".to_owned(), Some("desc".to_owned()));
        ws.tabs.push(TabRecipe {
            connection_address: "dimse://AET@host:104".to_owned(),
            kind: TabKind::Series,
            study_uid: Some("1.2".to_owned()),
            series_uid: Some("1.2.3".to_owned()),
            sop_uid: Some(sop.to_owned()),
            sop_class_uid: Some("1.2.840.10008.5.1.4.1.1.2".to_owned()),
            reg_sop_uid: None,
            label: "CT".to_owned(),
            mpr: None,
            diff: None,
            patient: Some(PatientRecipe {
                id: "P1".to_owned(),
                name: "DOE^JANE".to_owned(),
                birth_date: "19850312".to_owned(),
                sex: "F".to_owned(),
            }),
            pdf_preview: false,
            rt_images: None,
        });
        let recipe_src = dir.join(BUNDLE_RECIPE);
        crate::workspace::save_to_path(&ws, &recipe_src).unwrap();
        let dicom_src = dir.join("instance.dcm");
        std::fs::write(&dicom_src, b"DICM-stand-in").unwrap();

        let dest = dir.join("bundle.dwz");
        let (tx, rx) = std::sync::mpsc::channel::<ZipResult>();
        run_zip(
            vec![
                ZipEntry {
                    archive_path: BUNDLE_RECIPE.to_owned(),
                    source: recipe_src,
                },
                ZipEntry {
                    archive_path: format!("data/{sop}.dcm"),
                    source: dicom_src,
                },
            ],
            dest.clone(),
            tx,
            || {},
        );
        assert!(matches!(rx.iter().last(), Some(ZipResult::Done(_))));

        // Load: extract and parse exactly as `begin_load_workspace` does.
        let (guard, back) = extract_workspace_bundle(&dest).expect("extract bundle");
        assert_eq!(back.name, "Bundle");
        assert_eq!(back.tabs.len(), 1);
        assert_eq!(back.tabs[0].sop_uid.as_deref(), Some(sop));
        assert_eq!(back.tabs[0].patient.as_ref().unwrap().id, "P1");
        // The instance lands under the extraction root, which is what the
        // synthetic filesystem connection indexes and resolves by SOP UID.
        assert!(guard.path.join("data").join(format!("{sop}.dcm")).is_file());

        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `.dwz` without its recipe is rejected with a clear message rather than
    /// restoring an empty session.
    #[test]
    fn bundle_without_recipe_is_rejected() {
        let dir = std::env::temp_dir().join(format!("dwz_bad_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let stray = dir.join("stray.dcm");
        std::fs::write(&stray, b"x").unwrap();
        let dest = dir.join("bundle.dwz");
        let (tx, rx) = std::sync::mpsc::channel::<ZipResult>();
        run_zip(
            vec![ZipEntry {
                archive_path: "data/1.2.dcm".to_owned(),
                source: stray,
            }],
            dest.clone(),
            tx,
            || {},
        );
        let _ = rx.iter().last();

        let err = match extract_workspace_bundle(&dest) {
            Err(e) => e,
            Ok(_) => panic!("a bundle without {BUNDLE_RECIPE} must not load"),
        };
        assert!(err.contains(BUNDLE_RECIPE), "unexpected error: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundle_paths_are_detected_by_extension() {
        assert!(is_bundle_path(Path::new("/tmp/a.dwz")));
        assert!(is_bundle_path(Path::new("/tmp/a.DWZ")));
        assert!(!is_bundle_path(Path::new("/tmp/a.json")));
        assert!(!is_bundle_path(Path::new("/tmp/a")));
    }
}
