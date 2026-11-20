use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::DicomBrowserApp;
use super::super::types::{TabContent, TabGroup, TaskResult, ViewerTabInit};

/// Next id handed to a Delete tab. Monotonic and never reused, so the
/// enumeration result finds its tab even if the tab strip has been reordered
/// or shortened while the worker ran.
static NEXT_DELETE_ID: AtomicU64 = AtomicU64::new(1);

/// What a Delete tab should enumerate on its worker thread.
enum DeleteRequest {
    /// Every instance under a hierarchy scope (Patient / Study / Series / Instance).
    Scope(crate::backend::delete::DeleteScope),
    /// The transitive outgoing-reference closure of one instance.
    ReferenceTree(String),
}

impl DicomBrowserApp {
    /// Open a Delete confirmation tab for a hierarchy scope (Patient / Study /
    /// Series / Instance) and enumerate the affected instances in the background.
    pub(super) fn handle_delete_scope(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        ui: &mut egui::Ui,
    ) {
        use crate::backend::delete::DeleteScope;

        // Checked once for the whole scope: the indexing below stays in it.
        if !self.browser().has_node(pi, si, ri, ii) {
            self.tree_node_gone();
            return;
        }
        let Some(patient) = self.browser().patient(pi) else {
            self.tree_node_gone();
            return;
        };
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();
        let (scope, context_label, tab_label) = match (si, ri, ii) {
            (Some(si), Some(ri), Some(ii)) => {
                let study = &patient.studies[si];
                let series = &study.series[ri];
                let inst = &series.instances[ii];
                (
                    DeleteScope::Instance {
                        study_uid: study.study_instance_uid.clone(),
                        series_uid: series.series_instance_uid.clone(),
                        sop_uid: inst.sop_instance_uid.clone(),
                    },
                    format!(
                        "Instance #{} of [{}] {}",
                        inst.instance_number, series.modality, series.series_description
                    ),
                    format!("Delete: #{}", inst.instance_number),
                )
            }
            (Some(si), Some(ri), None) => {
                let study = &patient.studies[si];
                let series = &study.series[ri];
                (
                    DeleteScope::Series {
                        study_uid: study.study_instance_uid.clone(),
                        series_uid: series.series_instance_uid.clone(),
                    },
                    format!("Series [{}] {}", series.modality, series.series_description),
                    format!(
                        "Delete: [{}] {}",
                        series.modality, series.series_description
                    ),
                )
            }
            (Some(si), _, _) => {
                let study = &patient.studies[si];
                (
                    DeleteScope::Study {
                        study_uid: study.study_instance_uid.clone(),
                    },
                    format!("Study {} – {}", study.study_date, study.study_description),
                    format!("Delete: {}", study.study_description),
                )
            }
            _ => (
                DeleteScope::Patient {
                    patient_id: patient_id.clone(),
                    // The studies the tree shows for this patient; remote
                    // backends cannot re-find the patient reliably on their own
                    // (see `DeleteScope::Patient`).
                    study_uids: patient
                        .studies
                        .iter()
                        .map(|s| s.study_instance_uid.clone())
                        .collect(),
                },
                format!("Patient {patient_name} [{patient_id}]"),
                format!("Delete: {patient_name}"),
            ),
        };
        self.open_delete_tab(
            DeleteRequest::Scope(scope),
            context_label,
            tab_label,
            self.patient_group(pi),
            ui,
        );
    }

    /// Open a Delete-tree confirmation tab for the reference closure of an
    /// instance and enumerate that closure in the background.
    pub(super) fn handle_delete_tree(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ui: &mut egui::Ui,
    ) {
        let (Some(series), Some(inst)) = (
            self.browser().series(pi, si, ri),
            self.browser().instance(pi, si, ri, ii),
        ) else {
            self.tree_node_gone();
            return;
        };
        let context_label = format!(
            "Reference tree of #{} [{}] {}",
            inst.instance_number, series.modality, series.series_description
        );
        let tab_label = format!("Delete tree: #{}", inst.instance_number);
        let sop_uid = inst.sop_instance_uid.clone();
        self.open_delete_tab(
            DeleteRequest::ReferenceTree(sop_uid),
            context_label,
            tab_label,
            self.patient_group(pi),
            ui,
        );
    }

    /// Shared plumbing: push an empty Delete tab, make it active, and spawn a
    /// worker that enumerates the delete set and reports it back via
    /// `TaskResult::DeleteSetReady`.
    fn open_delete_tab(
        &mut self,
        request: DeleteRequest,
        context_label: String,
        tab_label: String,
        // Patient whose objects are being deleted; also files the tab under
        // that patient in the Viewer.
        group: TabGroup,
        ui: &mut egui::Ui,
    ) {
        use crate::backend::delete::CoverLevel;

        let Some(delete_backend) = self.browser().delete_backend.as_ref().map(Arc::clone) else {
            self.status = "Delete is not available for this backend.".to_owned();
            return;
        };

        let max_cover = match &request {
            DeleteRequest::Scope(scope) => scope.max_cover(),
            // A reference closure is an arbitrary instance set; never coalesce
            // it into series/study-level requests (filesystem-only anyway).
            DeleteRequest::ReferenceTree(_) => CoverLevel::Instance,
        };
        let (patient_name, patient_id) = match group.patient() {
            Some(p) => (p.name.clone(), p.id.clone()),
            None => (String::new(), String::new()),
        };
        let tab = crate::ui::delete_tab::DeleteTab::new(
            context_label,
            patient_name,
            patient_id,
            delete_backend.removal_mode(),
            max_cover,
        );
        let delete_id = NEXT_DELETE_ID.fetch_add(1, Ordering::Relaxed);
        self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group,
            label: tab_label,
            detail: None,
            content: TabContent::Delete {
                viewer: Box::new(tab),
                backend: Arc::clone(&delete_backend),
                browser_id: self.browser().id,
                delete_id,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            let result = match request {
                DeleteRequest::Scope(scope) => delete_backend.collect_scope(&scope),
                DeleteRequest::ReferenceTree(sop_uid) => {
                    delete_backend.collect_reference_closure(&sop_uid)
                }
            };
            // An enumeration failure is shown in the tab: an empty tree the user
            // cannot act on is otherwise indistinguishable from a scope that
            // genuinely holds nothing.
            let result = result.map_err(|e| {
                log::warn!("[APP] delete enumeration failed: {e}");
                e.0
            });
            let _ = tx.send(TaskResult::DeleteSetReady { delete_id, result });
            ctx.request_repaint();
        });
    }
}
