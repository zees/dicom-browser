use std::sync::Arc;

use crate::ui::create_zip_tab::{CreateZipTab, SCOPE_TREE_SALT};

use super::super::DicomBrowserApp;
use super::super::types::{TabContent, TabGroup, ViewerTabInit};
use super::scope_open::ScopeOpen;

impl DicomBrowserApp {
    /// Open a "Create Zip file…" tab for the selected scope. The scope tree,
    /// the temp folder and the background query + retrieval are set up by
    /// [`DicomBrowserApp::prepare_scope_fetch`], which the Anonymize tab shares.
    pub(super) fn handle_create_zip(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        ui: &mut egui::Ui,
    ) {
        let Some(open) = self.prepare_scope_fetch(pi, si, ri, ii, "Zip", SCOPE_TREE_SALT, ui)
        else {
            return;
        };
        self.push_zip_tab(open, self.active_origin_address(), self.patient_group(pi));
    }

    /// Open the Zip tab on a fetch that is already running — from the tree,
    /// or from a selection tab's checked set (plan-67 §4.4).
    pub(super) fn push_zip_tab(
        &mut self,
        open: ScopeOpen,
        origin_address: String,
        group: TabGroup,
    ) {
        let tab = CreateZipTab::new(
            open.context_label,
            open.tree,
            Arc::clone(&open.temp_guard),
            Arc::clone(&open.cancel),
            open.rx,
        );

        self.push_tab(ViewerTabInit {
            origin_address,
            group,
            label: open.tab_label,
            detail: None,
            content: TabContent::CreateZip {
                viewer: Box::new(tab),
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }
}
