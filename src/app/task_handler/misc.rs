use crate::backend::BackendError;
use crate::backend::delete::DeleteTarget;
use crate::backend::references::{InstanceReference, RefsLoadState};

use super::super::DicomBrowserApp;
use super::super::tab_ids::tab_mut;
use super::super::types::{TabContent, TabId};

impl DicomBrowserApp {
    pub(super) fn on_fhir_resource_ready(
        &mut self,
        tab_id: TabId,
        result: Result<serde_json::Value, String>,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::FhirResource {
                viewer, loading, ..
            } = &mut tab.content
        {
            match result {
                Ok(resource) => {
                    viewer.set_resource(resource);
                    if let Some(label) = viewer.tab_label() {
                        tab.label = label;
                    }
                    self.status = "ImagingStudy loaded".to_owned();
                }
                Err(e) => {
                    viewer.set_error(e.clone());
                    self.status = format!("ImagingStudy load failed: {e}");
                }
            }
            *loading = false;
        }
    }

    pub(super) fn on_references_loaded(
        &mut self,
        browser_id: u64,
        sop_uid: String,
        result: Result<(Vec<InstanceReference>, Vec<InstanceReference>), BackendError>,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return; // tab closed
        };
        let entry = self.browser_tabs[bi]
            .instance_refs
            .entry(sop_uid)
            .or_default();
        match result {
            Ok((from, to)) => {
                entry.from = from;
                entry.to = to;
                entry.load_state = RefsLoadState::Loaded;
            }
            Err(e) => {
                entry.load_state = RefsLoadState::Error(e.0);
            }
        }
    }

    pub(super) fn on_zip_extracted(
        &mut self,
        temp_guard: std::sync::Arc<crate::app::TempDirGuard>,
        zip_name: String,
    ) {
        // Like a folder, an archive opens in its own tree tab rather than
        // replacing what is browsed (see `process_local_paths`).
        if self.browser_tabs[self.active_browser].connection.is_some() {
            self.new_browser_tab();
        }
        let dir_path = temp_guard.path.to_string_lossy().into_owned();
        self.address_bar.current = dir_path.clone();
        self.address_bar.editing = dir_path;
        self.address_bar.search.clear();
        self.status = format!("Extracted: {} — scanning…", zip_name);
        // connect_to_address() drops any previous zip guard; set the
        // new one afterwards so it outlives the background scan.
        self.connect_to_address();
        self.browser_tabs[self.active_browser].backend_zip_guard = Some(temp_guard);
    }

    pub(super) fn on_zip_extract_failed(&mut self, error: String) {
        self.status = format!("ZIP extraction failed: {error}");
    }

    pub(super) fn on_delete_set_ready(
        &mut self,
        delete_id: u64,
        result: Result<Vec<DeleteTarget>, String>,
    ) {
        self.status = match &result {
            Ok(targets) if targets.is_empty() => "Delete: nothing found for this scope.".to_owned(),
            Ok(targets) => format!("Delete: {} instance(s) to review.", targets.len()),
            Err(e) => format!("Delete: could not determine what to delete: {e}"),
        };
        // Addressed by id, not by index: the tab strip may have changed while
        // the enumeration ran.
        let viewer = self
            .instance_tabs
            .iter_mut()
            .find_map(|tab| match &mut tab.content {
                TabContent::Delete {
                    viewer,
                    delete_id: id,
                    ..
                } if *id == delete_id => Some(viewer),
                _ => None,
            });
        if let Some(viewer) = viewer {
            viewer.set_result(result);
        }
    }

    /// *Select with references…*: fill selection tab `tab` with the collected
    /// closure (plan-78 §4.2). A closed tab, or a result for a setting the
    /// user has toggled away from since, is dropped.
    pub(super) fn on_reference_closure_ready(
        &mut self,
        tab: TabId,
        complete_image_series: bool,
        result: Result<crate::backend::reference_closure::ResolvedClosure, String>,
    ) {
        use super::super::search_results::reference_tree;
        use crate::ui::selection_tab::SCOPE_TREE_SALT;

        let Some(tab) = tab_mut(&mut self.instance_tabs, tab) else {
            return;
        };
        let TabContent::Selection { viewer, .. } = &mut tab.content else {
            return;
        };
        let Some(refs) = viewer.reference_selection() else {
            return;
        };
        if refs.complete_image_series != complete_image_series {
            log::debug!("[APP] select with references: stale result dropped");
            return;
        }
        let seed_label = refs.seed_label.clone();
        match result {
            Ok(closure) => {
                let patient = (
                    viewer.tree().patient_name().to_owned(),
                    viewer.tree().patient_id().to_owned(),
                );
                let rt = reference_tree(&closure, (&patient.0, &patient.1), SCOPE_TREE_SALT);
                let context_label = format!(
                    "{seed_label} and {} references ({} instance{} in {} series)",
                    if refs.seeds.len() == 1 {
                        "its"
                    } else {
                        "their"
                    },
                    rt.instances,
                    if rt.instances == 1 { "" } else { "s" },
                    rt.series
                );
                self.status = format!("Select with references: {context_label}");
                viewer.set_reference_tree(rt.tree, context_label, rt.warnings);
            }
            Err(e) => {
                self.status = format!("Select with references failed: {e}");
                viewer.set_reference_error(e);
            }
        }
    }

    pub(super) fn on_delete_done(&mut self, browser_id: u64, deleted: usize, failed: usize) {
        self.status = if failed == 0 {
            format!("Deleted {deleted} instance(s).")
        } else {
            format!("Deleted {deleted} instance(s); {failed} failed.")
        };
        // Refresh the browser tab the delete originated from (if it
        // is still open).
        if let Some(bi) = self.browser_idx_by_id(browser_id) {
            self.refresh_tab_from_backend(bi);
        }
    }

    /// A *replace the originals* run rewrote files in a folder connection.
    /// The update is not cosmetic: until the index learns of the rewrite it
    /// still describes the data that was replaced (plan-33 §9.3). The run
    /// re-indexed exactly the files it touched (plan-56 §2); only when that
    /// could not be gathered does the whole tab refresh.
    pub(super) fn on_anonymize_done(
        &mut self,
        browser_id: u64,
        written: usize,
        failed: usize,
        rewrite: Option<Box<crate::app::types::Rewrite>>,
        ctx: &egui::Context,
    ) {
        let mut status = if failed == 0 {
            format!("Rewrote {written} instance(s) in place; the originals are in the recycle bin.")
        } else {
            format!(
                "Rewrote {written} instance(s) in place ({failed} failed); the originals \
                 are in the recycle bin."
            )
        };
        match rewrite {
            Some(rewrite) => {
                let marked =
                    self.apply_rewrite(rewrite.updates, &rewrite.touched, &rewrite.sops, None, ctx);
                if marked > 0 {
                    status.push_str(&format!(
                        " {marked} open tab(s) show data from before the change."
                    ));
                }
            }
            None => {
                if let Some(bi) = self.browser_idx_by_id(browser_id) {
                    self.refresh_tab_from_backend(bi);
                }
            }
        }
        self.status = status;
    }
}
