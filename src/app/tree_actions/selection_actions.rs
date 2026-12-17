//! *Select instances…* (plan-67 §4): open the query-only selection tab, and
//! hand its checked set on to Trans-Move, Download, Zip or Anonymize. The search
//! panel's *Show results* opens the same tab on the hits (§5), and the main
//! tree's Ctrl/Shift-click picks on exactly those instances (§7).

use std::sync::Arc;

use crate::app::scope_fetch_worker::FetchMode;
use crate::backend::trans_move::TransMoveSource;
use crate::ui::anonymize_tab::ScopeLevel;
use crate::ui::selection_tab::{
    ReferenceSelection, SCOPE_TREE_SALT, SelectionRequest, SelectionTab,
};

use super::super::DicomBrowserApp;
use super::super::reference_selection_worker::{ClosureTarget, spawn_reference_closure};
use super::super::search_results::{SearchScope, picked_tree, results_tree};
use super::super::types::{TabContent, ViewerTabInit};
use super::scope_open::{SeededScope, scope_labels, spawn_scope_fetch};

impl DicomBrowserApp {
    /// Open a selection tab on a patient, study or series of the active
    /// browser tab. Everything starts checked; nothing is downloaded.
    pub(super) fn handle_open_selection(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
    ) {
        let Some(backend) = self.browser().backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let backend = Arc::clone(backend);
        let browser_id = self.browser().id;
        let Some(seeded) = self.seed_scope(pi, si, ri, None, "Select", SCOPE_TREE_SALT) else {
            self.tree_node_gone();
            return;
        };
        let (cancel, rx) = spawn_scope_fetch(
            Arc::clone(&backend),
            seeded.scope,
            FetchMode::QueryOnly,
            self.worker(),
        );
        let tab = SelectionTab::new(seeded.context_label, seeded.tree.query_only(), cancel, rx);

        self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: seeded.tab_label,
            detail: None,
            content: TabContent::Selection {
                viewer: Box::new(tab),
                backend,
                browser_id,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }

    /// *Select instances (n)…*: open a selection tab with exactly the
    /// instances picked by Ctrl/Shift-click in the active browser tab
    /// checked (plan-67 §7). Like search results, the tree is copied out of
    /// the browser model as UIDs, with nothing left to query.
    pub(super) fn handle_open_multi_selection(&mut self) {
        let tab = self.browser();
        let Some(backend) = tab.backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let Some((pi, picks)) = tab.multi_selection.resolve(&tab.patients) else {
            self.status = "The picked instances are no longer in the tree".to_owned();
            return;
        };
        let backend = Arc::clone(backend);
        let browser_id = tab.id;
        let tree = picked_tree(&tab.patients, pi, &picks, SCOPE_TREE_SALT);
        let Some(patient) = tab.patient(pi) else {
            self.tree_node_gone();
            return;
        };
        let (_, patient_label) = scope_labels(patient, None, None, None, "");
        let n = picks.len();
        let viewer =
            SelectionTab::picked(format!("{n} picked instance(s) of {patient_label}"), tree);

        self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: format!("Select: {n} picked"),
            detail: None,
            content: TabContent::Selection {
                viewer: Box::new(viewer),
                backend,
                browser_id,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }

    /// *Select with references…* (plan-78): open a selection tab on one
    /// instance (`Some` position) or the Ctrl/Shift picks (`None`) plus
    /// everything they reference. The seeds' UIDs are read now; the tab
    /// shows "Collecting references…" until the worker reports back to its
    /// [`TabId`](crate::app::types::TabId).
    pub(super) fn handle_select_with_references(
        &mut self,
        at: Option<(usize, usize, usize, usize)>,
    ) {
        let tab = &self.browser_tabs[self.active_browser];
        let Some(backend) = tab.backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let Some(references) = tab.reference_backend.clone() else {
            self.status = "Select with references needs a folder connection".to_owned();
            return;
        };
        let (pi, seeds, seed_label) = match at {
            Some((pi, si, ri, ii)) => {
                let Some((series, inst)) = tab
                    .patients
                    .get(pi)
                    .and_then(|p| p.studies.get(si))
                    .and_then(|st| st.series.get(ri))
                    .and_then(|s| Some((s, s.instances.get(ii)?)))
                else {
                    return;
                };
                let label = if inst.instance_number.trim().is_empty() {
                    series.modality.clone()
                } else {
                    format!("{} #{}", series.modality, inst.instance_number.trim())
                };
                (pi, vec![inst.sop_instance_uid.clone()], label)
            }
            None => {
                let Some((pi, picks)) = tab.multi_selection.resolve(&tab.patients) else {
                    self.status = "The picked instances are no longer in the tree".to_owned();
                    return;
                };
                let seeds: Vec<String> = picks
                    .iter()
                    .filter_map(|&(si, ri, ii)| {
                        let inst = tab.patients[pi]
                            .studies
                            .get(si)?
                            .series
                            .get(ri)?
                            .instances
                            .get(ii)?;
                        Some(inst.sop_instance_uid.clone())
                    })
                    .collect();
                let n = seeds.len();
                (pi, seeds, format!("{n} picked instances"))
            }
        };
        if seeds.is_empty() {
            return;
        }
        let backend = Arc::clone(backend);
        let browser_id = tab.id;
        let patient = &tab.patients[pi];
        let (patient_name, patient_id) = (patient.patient_name.clone(), patient.patient_id.clone());

        let selection =
            ReferenceSelection::new(seeds.clone(), seed_label.clone(), Arc::clone(&references));
        let complete = selection.complete_image_series;
        let viewer = SelectionTab::references_pending(
            format!("{seed_label} — collecting references…"),
            patient_name,
            patient_id,
            selection,
        );
        let (idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: format!("Refs: {seed_label}"),
            detail: None,
            content: TabContent::Selection {
                viewer: Box::new(viewer),
                backend,
                browser_id,
            },
        });
        self.active_tab = idx;
        self.show_viewer = true;
        spawn_reference_closure(
            references,
            seeds,
            complete,
            ClosureTarget::SelectionTab(tab_id),
            self.worker(),
        );
    }

    /// *Complete image series* was toggled in selection tab `tab_idx`:
    /// collect its closure again with the new setting.
    fn recollect_references(&mut self, tab_idx: usize) {
        let Some(tab) = self.instance_tabs.get_mut(tab_idx) else {
            return;
        };
        let tab_id = tab.id;
        let TabContent::Selection { viewer, .. } = &mut tab.content else {
            return;
        };
        let Some(refs) = viewer.reference_selection() else {
            return;
        };
        let (references, seeds, complete) = (
            Arc::clone(&refs.references),
            refs.seeds.clone(),
            refs.complete_image_series,
        );
        viewer.mark_references_loading();
        spawn_reference_closure(
            references,
            seeds,
            complete,
            ClosureTarget::SelectionTab(tab_id),
            self.worker(),
        );
    }

    /// *Show results*: open a selection tab on the hits of the finished
    /// search in browser tab `tab_idx`. The hits are copied out as UIDs now,
    /// so the tab no longer depends on the tree's positions.
    pub(in crate::app) fn open_search_results(&mut self, tab_idx: usize) {
        let tab = &self.browser_tabs[tab_idx];
        if !tab.search_marks.active || tab.search.running {
            return;
        }
        let Some(backend) = tab.backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let backend = Arc::clone(backend);
        let browser_id = tab.id;
        // Active marks were computed against the positions the scope resolves
        // to now: every reshape that could move it clears them.
        let Some((pi, si, ri, ii)) = tab.search_scope() else {
            return;
        };
        let Some(patient) = tab.patients.get(pi) else {
            return;
        };
        let scope = SearchScope { si, ri, ii };
        let tree = results_tree(&tab.patients, pi, scope, &tab.search_marks, SCOPE_TREE_SALT);
        let (_, scope_label) = scope_labels(patient, scope.si, scope.ri, scope.ii, "");
        let needle = &tab.search_marks.needle;
        let label = format!("Results: \"{needle}\"");
        let context_label = format!("hits for \"{needle}\" in {scope_label}");
        let viewer = SelectionTab::search_results(context_label, tree);

        self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label,
            detail: None,
            content: TabContent::Selection {
                viewer: Box::new(viewer),
                backend,
                browser_id,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }

    /// A selection tab's *Trans-Move…*, *Download…*, *Create Zip file…* or
    /// *Modify / Anonymize…*. Everything acts on the backend the tab was
    /// opened on.
    pub(in crate::app) fn handle_selection_request(
        &mut self,
        tab_idx: usize,
        request: SelectionRequest,
        ctx: &egui::Context,
    ) {
        if request == SelectionRequest::RecollectReferences {
            self.recollect_references(tab_idx);
            return;
        }
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let TabContent::Selection {
            viewer,
            backend,
            browser_id,
        } = &tab.content
        else {
            return;
        };
        let backend = Arc::clone(backend);
        let browser_id = *browser_id;
        let origin_address = tab.origin_address.clone();
        let group = tab.group.clone();

        match request {
            SelectionRequest::TransMove => {
                let spec = viewer.tree().to_trans_move_spec(format!(
                    "{} — selection from {}",
                    backend.name(),
                    viewer.context_label
                ));
                let first_addr = self
                    .address_bar
                    .history
                    .first()
                    .map(|c| c.address().to_owned());
                if !self.trans_move_dialog.open_for(
                    spec,
                    TransMoveSource::Backend(backend),
                    first_addr.as_deref(),
                ) {
                    self.status = super::super::trans_move::TRANSFER_BUSY.to_owned();
                }
            }
            SelectionRequest::Download => {
                let spec = viewer.tree().to_trans_move_spec(format!(
                    "{} — selection from {}",
                    backend.name(),
                    viewer.context_label
                ));
                self.pick_folder_and_download(spec, TransMoveSource::Backend(backend), ctx);
            }
            SelectionRequest::CreateZip => {
                let salt = crate::ui::create_zip_tab::SCOPE_TREE_SALT;
                let seeded = checked_scope(viewer, "Zip", salt);
                if let Some(open) = self.start_scope_fetch(backend, seeded, salt) {
                    self.push_zip_tab(open, origin_address, group);
                }
            }
            SelectionRequest::Anonymize => {
                let salt = crate::ui::anonymize_tab::SCOPE_TREE_SALT;
                let seeded = checked_scope(viewer, "Modify", salt);
                if let Some(open) = self.start_scope_fetch(Arc::clone(&backend), seeded, salt) {
                    self.push_anonymize_tab(
                        open,
                        ScopeLevel::Selection,
                        backend,
                        browser_id,
                        origin_address,
                        group,
                    );
                }
            }
            SelectionRequest::RecollectReferences => {}
        }
    }
}

/// The selection's checked instances as a scope that retrieves exactly them.
fn checked_scope(viewer: &SelectionTab, prefix: &str, salt: &'static str) -> SeededScope {
    let (tree, scope) = viewer.tree().checked_subset(salt);
    let (instances, _) = viewer.tree().selection_counts();
    let series = viewer.tree().checked_series_count();
    SeededScope {
        tree,
        scope,
        tab_label: format!("{prefix}: {instances} selected"),
        context_label: format!(
            "{instances} selected instance(s) in {series} series — {}",
            viewer.context_label
        ),
    }
}
