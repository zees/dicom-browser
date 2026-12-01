use crate::app::spawn::spawn_stream;
use std::sync::Arc;

use crate::backend::{AddressKind, DicomBackend, classify_address};
use crate::ui::anonymize_tab::{AnonymizeTab, SCOPE_TREE_SALT, ScopeLevel, SourceKind};

use super::super::DicomBrowserApp;
use super::super::types::{TabContent, TabGroup, ViewerTabInit};
use super::scope_open::ScopeOpen;

impl DicomBrowserApp {
    /// Open a "Modify / Anonymize…" tab for the selected scope (plan-33 §9.5,
    /// plan-56). The scope tree and the background fetch are shared with
    /// *Create Zip file…*; what differs is the tab that renders them.
    pub(in crate::app) fn handle_anonymize(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
    ) {
        let Some(backend) = self.browser().backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let backend = Arc::clone(backend);
        let browser_id = self.browser().id;
        let level = match (si, ri, ii) {
            (None, _, _) => ScopeLevel::Patient,
            (Some(_), None, _) => ScopeLevel::Study,
            (Some(_), Some(_), None) => ScopeLevel::Series,
            (Some(_), Some(_), Some(_)) => ScopeLevel::Instance,
        };

        let Some(open) = self.prepare_scope_fetch(pi, si, ri, ii, "Modify", SCOPE_TREE_SALT) else {
            return;
        };
        let origin_address = self.active_origin_address();
        let group = self.patient_group(pi);
        self.push_anonymize_tab(open, level, backend, browser_id, origin_address, group);
    }

    /// Open the Anonymize tab on a fetch that is already running — from the
    /// tree, or from a selection tab's checked set (plan-67 §4.4). `backend`
    /// and `browser_id` are where the scope was read from.
    pub(super) fn push_anonymize_tab(
        &mut self,
        open: ScopeOpen,
        level: ScopeLevel,
        backend: Arc<dyn DicomBackend>,
        browser_id: u64,
        origin_address: String,
        group: TabGroup,
    ) {
        // Which destinations the tab may offer is decided by the source: only a
        // local folder can have its files replaced (plan-33 §9.3).
        let source = match classify_address(&origin_address) {
            AddressKind::FileSystem => SourceKind::Folder,
            AddressKind::Dimse | AddressKind::DICOMweb => SourceKind::Connection,
        };
        let references = self
            .browser_idx_by_id(browser_id)
            .and_then(|bi| self.browser_tabs[bi].reference_backend.clone());
        // The archive root of a folder connection is its address.
        let archive_root =
            (source == SourceKind::Folder).then(|| std::path::PathBuf::from(&origin_address));

        let tab = AnonymizeTab::new(
            open.context_label,
            open.tree,
            source,
            level,
            references.is_some(),
            archive_root,
            Arc::clone(&open.temp_guard),
            Arc::clone(&open.cancel),
            open.rx,
        );

        self.push_tab(ViewerTabInit {
            origin_address,
            group,
            label: open.tab_label,
            detail: None,
            content: TabContent::Anonymize {
                viewer: Box::new(tab),
                backend,
                browser_id,
                references,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }

    /// A *Modify / Anonymize* tab asks for a preview, a reference check or a
    /// wider scope (plan-56 §4–5).
    pub(in crate::app) fn handle_modify_tool(
        &mut self,
        tab_idx: usize,
        request: crate::ui::anonymize_tab::TabRequest,
        ui: &mut egui::Ui,
    ) {
        use crate::ui::anonymize_tab::TabRequest;
        let ctx = ui.ctx().clone();
        match request {
            TabRequest::Run(_) => {} // routed as `StartAnonymize`
            TabRequest::Preview(request) => {
                spawn_stream("anonymize-preview", self.worker(), move |_| {
                    crate::app::anonymize_worker::run_preview(request, ctx);
                });
            }
            TabRequest::CheckReferences(request) => {
                let references = match self.instance_tabs.get(tab_idx).map(|t| &t.content) {
                    Some(TabContent::Anonymize {
                        references: Some(r),
                        ..
                    }) => Arc::clone(r),
                    _ => {
                        let _ = request
                            .tx
                            .send(Err("this connection keeps no reference index".to_owned()));
                        return;
                    }
                };
                spawn_stream("anonymize-ref-check", self.worker(), move |_| {
                    crate::app::anonymize_worker::run_ref_check(references, request, ctx);
                });
            }
            TabRequest::Widen(request) => self.widen_modify_scope(tab_idx, request),
            TabRequest::HeaderScan(request) => {
                spawn_stream("anonymize-header-scan", self.worker(), move |_| {
                    crate::app::anonymize_worker::run_header_scan(request, ctx);
                });
            }
            TabRequest::DefineInViewer(request) => {
                self.open_deface_viewer(tab_idx, request);
            }
            TabRequest::ShowViewer(id) => self.show_tab_by_id(id),
            TabRequest::ViewReport(view) => self.open_local_pdf_object(&view.path, &view.obj),
        }
    }

    /// Open the tool again on the patient or study, carrying the settings.
    /// The scope is resolved in the browser tab the original was opened from,
    /// by identity — the tree may have changed since.
    fn widen_modify_scope(
        &mut self,
        tab_idx: usize,
        request: crate::ui::anonymize_tab::WidenRequest,
    ) {
        let Some(TabContent::Anonymize { browser_id, .. }) =
            self.instance_tabs.get(tab_idx).map(|t| &t.content)
        else {
            return;
        };
        let Some(bi) = self.browser_idx_by_id(*browser_id) else {
            self.status = "The browser tab this scope came from is closed.".to_owned();
            return;
        };
        let patients = &self.browser_tabs[bi].patients;
        let Some(pi) = patients
            .iter()
            .position(|p| p.patient_id == request.patient_id)
        else {
            self.status = format!(
                "Patient {} is no longer in the tree; reload it and try again.",
                request.patient_id
            );
            return;
        };
        let si = match request.to {
            ScopeLevel::Patient => None,
            _ => {
                let Some(si) = request.study_uid.as_deref().and_then(|uid| {
                    patients[pi]
                        .studies
                        .iter()
                        .position(|s| s.study_instance_uid == uid)
                }) else {
                    self.status = "That study is no longer in the tree.".to_owned();
                    return;
                };
                Some(si)
            }
        };
        // `handle_anonymize` works on the active browser tab.
        let previous = self.active_browser;
        self.active_browser = bi;
        let before = self.instance_tabs.len();
        self.handle_anonymize(pi, si, None, None);
        self.active_browser = previous;
        if self.instance_tabs.len() > before
            && let Some(TabContent::Anonymize { viewer, .. }) =
                self.instance_tabs.last_mut().map(|t| &mut t.content)
        {
            viewer.adopt_config(request.config);
        }
    }
}
