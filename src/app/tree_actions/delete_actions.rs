use std::sync::Arc;

use super::super::DicomBrowserApp;
use super::super::types::{TabContent, TaskResult, ViewerTab};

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

        let patient = &self.browser_tabs[self.active_browser].patients[pi];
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
                DeleteScope::Patient(patient_id.clone()),
                format!("Patient {patient_name} [{patient_id}]"),
                format!("Delete: {patient_name}"),
            ),
        };
        self.open_delete_tab(
            DeleteRequest::Scope(scope),
            context_label,
            tab_label,
            patient_name,
            patient_id,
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
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();
        let series = &patient.studies[si].series[ri];
        let inst = &series.instances[ii];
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
            patient_name,
            patient_id,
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
        patient_name: String,
        patient_id: String,
        ui: &mut egui::Ui,
    ) {
        use crate::backend::delete::CoverLevel;

        let Some(delete_backend) = self.browser_tabs[self.active_browser]
            .delete_backend
            .as_ref()
        else {
            self.status = "Delete is not available for this backend.".to_owned();
            return;
        };

        let max_cover = match &request {
            DeleteRequest::Scope(scope) => scope.max_cover(),
            // A reference closure is an arbitrary instance set; never coalesce
            // it into series/study-level requests (filesystem-only anyway).
            DeleteRequest::ReferenceTree(_) => CoverLevel::Instance,
        };
        let tab = crate::ui::delete_tab::DeleteTab::new(
            context_label,
            patient_name,
            patient_id,
            delete_backend.removal_mode(),
            max_cover,
        );
        self.instance_tabs.push(ViewerTab {
            origin_address: self.active_origin_address(),
            label: tab_label,
            content: TabContent::Delete {
                viewer: Box::new(tab),
                backend: Arc::clone(delete_backend),
                browser_id: self.browser_tabs[self.active_browser].id,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
        let tab_idx = self.active_tab;

        let delete_backend = Arc::clone(delete_backend);
        let tx = self.task_tx.clone();
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            let result = match request {
                DeleteRequest::Scope(scope) => delete_backend.collect_scope(&scope),
                DeleteRequest::ReferenceTree(sop_uid) => {
                    delete_backend.collect_reference_closure(&sop_uid)
                }
            };
            let targets = match result {
                Ok(targets) => targets,
                Err(e) => {
                    log::warn!("[APP] delete enumeration failed: {e}");
                    Vec::new()
                }
            };
            let _ = tx.send(TaskResult::DeleteSetReady { tab_idx, targets });
            ctx.request_repaint();
        });
    }
}
