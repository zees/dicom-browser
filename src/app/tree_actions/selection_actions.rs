//! *Select instances…* (plan-67 §4): open the query-only selection tab, and
//! hand its checked set on to Trans-Move, Zip or Anonymize.

use std::sync::Arc;

use crate::app::scope_fetch_worker::FetchMode;
use crate::backend::trans_move::TransMoveSource;
use crate::ui::anonymize_tab::ScopeLevel;
use crate::ui::selection_tab::{SCOPE_TREE_SALT, SelectionRequest, SelectionTab};

use super::super::DicomBrowserApp;
use super::super::types::{TabContent, ViewerTabInit};
use super::scope_open::{SeededScope, spawn_scope_fetch};

impl DicomBrowserApp {
    /// Open a selection tab on a patient, study or series of the active
    /// browser tab. Everything starts checked; nothing is downloaded.
    pub(super) fn handle_open_selection(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ui: &mut egui::Ui,
    ) {
        let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let backend = Arc::clone(backend);
        let browser_id = self.browser_tabs[self.active_browser].id;
        let seeded = self.seed_scope(pi, si, ri, None, "Select", SCOPE_TREE_SALT);
        let (cancel, rx) = spawn_scope_fetch(
            Arc::clone(&backend),
            seeded.scope,
            FetchMode::QueryOnly,
            ui.ctx(),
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

    /// A selection tab's *Trans-Move…*, *Create Zip file…* or *Modify /
    /// Anonymize…*. Everything acts on the backend the tab was opened on.
    pub(in crate::app) fn handle_selection_request(
        &mut self,
        tab_idx: usize,
        request: SelectionRequest,
        ui: &mut egui::Ui,
    ) {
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
                self.trans_move_dialog.open_for(
                    spec,
                    TransMoveSource::Backend(backend),
                    first_addr.as_deref(),
                );
            }
            SelectionRequest::CreateZip => {
                let salt = crate::ui::create_zip_tab::SCOPE_TREE_SALT;
                let seeded = checked_scope(viewer, "Zip", salt);
                if let Some(open) = self.start_scope_fetch(backend, seeded, salt, ui.ctx()) {
                    self.push_zip_tab(open, origin_address, group);
                }
            }
            SelectionRequest::Anonymize => {
                let salt = crate::ui::anonymize_tab::SCOPE_TREE_SALT;
                let seeded = checked_scope(viewer, "Modify", salt);
                if let Some(open) =
                    self.start_scope_fetch(Arc::clone(&backend), seeded, salt, ui.ctx())
                {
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
