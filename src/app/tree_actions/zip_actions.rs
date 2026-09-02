use std::sync::Arc;

use crate::ui::create_zip_tab::{CreateZipTab, SCOPE_TREE_SALT};

use super::super::DicomBrowserApp;
use super::super::types::{TabContent, ViewerTab};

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

        let tab = CreateZipTab::new(
            open.context_label,
            open.tree,
            Arc::clone(&open.temp_guard),
            Arc::clone(&open.cancel),
            open.rx,
        );

        self.instance_tabs.push(ViewerTab {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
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
