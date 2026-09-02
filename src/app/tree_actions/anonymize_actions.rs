use std::sync::Arc;

use crate::backend::{AddressKind, classify_address};
use crate::ui::anonymize_tab::{AnonymizeTab, SCOPE_TREE_SALT, SourceKind};

use super::super::DicomBrowserApp;
use super::super::types::{TabContent, ViewerTab};

impl DicomBrowserApp {
    /// Open an "Anonymize…" tab for the selected scope (plan-33 §9.5). The
    /// scope tree and the background fetch are shared with *Create Zip file…*;
    /// what differs is the tab that renders them.
    pub(super) fn handle_anonymize(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        ui: &mut egui::Ui,
    ) {
        // Which destinations the tab may offer is decided by the source: only a
        // local folder can have its files replaced (plan-33 §9.3).
        let source = match classify_address(&self.active_origin_address()) {
            AddressKind::FileSystem => SourceKind::Folder,
            AddressKind::Dimse | AddressKind::DICOMweb => SourceKind::Connection,
        };
        let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let backend = Arc::clone(backend);
        let browser_id = self.browser_tabs[self.active_browser].id;

        let Some(open) =
            self.prepare_scope_fetch(pi, si, ri, ii, "Anonymize", SCOPE_TREE_SALT, ui)
        else {
            return;
        };

        // The archive root of a folder connection is its address.
        let archive_root = (source == SourceKind::Folder)
            .then(|| std::path::PathBuf::from(self.active_origin_address()));

        let tab = AnonymizeTab::new(
            open.context_label,
            open.tree,
            source,
            archive_root,
            Arc::clone(&open.temp_guard),
            Arc::clone(&open.cancel),
            open.rx,
        );

        self.instance_tabs.push(ViewerTab {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: open.tab_label,
            detail: None,
            content: TabContent::Anonymize {
                viewer: Box::new(tab),
                backend,
                browser_id,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }
}
