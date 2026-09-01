use std::sync::Arc;

use crate::app::TempDirGuard;
use crate::backend::scope_fetch::{ScopeFetchMsg, ScopeSpec};
use crate::ui::create_zip_tab::{CreateZipTab, SCOPE_TREE_SALT};
use crate::ui::scope_tree::ScopeTree;

use super::super::DicomBrowserApp;
use super::super::types::{TabContent, ViewerTab};

impl DicomBrowserApp {
    /// Open a "Create Zip file…" tab for the selected scope and spawn the
    /// background query + retrieval worker.
    pub(super) fn handle_create_zip(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        ui: &mut egui::Ui,
    ) {
        use super::super::scope_fetch_worker::run_scope_fetch;

        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();

        // Per-tab temporary folder for retrieved instances. Wrapped in a
        // shared guard so it is removed only once both the tab and the worker
        // have released it. `cancel` lets the tab stop the worker on close.
        let temp_dir =
            std::env::temp_dir().join(format!("dicom-browser-zip-{}", uuid::Uuid::new_v4()));
        if let Err(e) = std::fs::create_dir_all(&temp_dir) {
            self.status = format!("Failed to create temp folder: {e}");
            return;
        }
        let temp_guard = Arc::new(TempDirGuard { path: temp_dir });
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));

        // Tab strip label + hover label for the chosen scope.
        let (tab_label, context_label) = match (si, ri, ii) {
            (Some(si), Some(ri), Some(ii)) => {
                let series = &patient.studies[si].series[ri];
                let inst = &series.instances[ii];
                (
                    format!("Zip: #{}", inst.instance_number),
                    format!(
                        "Instance #{} of [{}] {}",
                        inst.instance_number, series.modality, series.series_description
                    ),
                )
            }
            (Some(si), Some(ri), None) => {
                let series = &patient.studies[si].series[ri];
                (
                    format!("Zip: [{}] {}", series.modality, series.series_description),
                    format!(
                        "Series [{}] {} ({} img)",
                        series.modality,
                        series.series_description,
                        series.instances.len()
                    ),
                )
            }
            (Some(si), _, _) => {
                let study = &patient.studies[si];
                (
                    format!("Zip: {}", study.study_description),
                    format!("Study {} – {}", study.study_date, study.study_description),
                )
            }
            _ => (
                format!("Zip: {}", patient_name),
                format!("Patient {} [{}]", patient_name, patient_id),
            ),
        };

        let (tx, rx) = std::sync::mpsc::channel::<ScopeFetchMsg>();
        let mut tree = ScopeTree::new(patient_name, patient_id, SCOPE_TREE_SALT);

        // Seed the initial tree from the in-memory model and build the worker scope.
        let scope = match (si, ri, ii) {
            // Patient scope: every study of the patient.
            (None, _, _) => {
                let mut uids = Vec::new();
                for study in &patient.studies {
                    tree.seed_study(
                        study.study_instance_uid.clone(),
                        study.study_date.clone(),
                        study.study_description.clone(),
                        true,
                        true,
                    );
                    uids.push(study.study_instance_uid.clone());
                }
                ScopeSpec::Studies(uids)
            }
            // Study scope.
            (Some(si), None, _) => {
                let study = &patient.studies[si];
                tree.seed_study(
                    study.study_instance_uid.clone(),
                    study.study_date.clone(),
                    study.study_description.clone(),
                    true,
                    true,
                );
                ScopeSpec::Studies(vec![study.study_instance_uid.clone()])
            }
            // Series scope.
            (Some(si), Some(ri), None) => {
                let study = &patient.studies[si];
                let series = &study.series[ri];
                tree.seed_study(
                    study.study_instance_uid.clone(),
                    study.study_date.clone(),
                    study.study_description.clone(),
                    false,
                    true,
                );
                tree.seed_series(
                    &study.study_instance_uid,
                    series.series_instance_uid.clone(),
                    series.modality.clone(),
                    series.series_description.clone(),
                    true,
                    true,
                );
                ScopeSpec::Series(vec![(
                    study.study_instance_uid.clone(),
                    series.series_instance_uid.clone(),
                    series.modality.clone(),
                )])
            }
            // Instance scope.
            (Some(si), Some(ri), Some(ii)) => {
                let study = &patient.studies[si];
                let series = &study.series[ri];
                let inst = &series.instances[ii];
                tree.seed_study(
                    study.study_instance_uid.clone(),
                    study.study_date.clone(),
                    study.study_description.clone(),
                    false,
                    true,
                );
                tree.seed_series(
                    &study.study_instance_uid,
                    series.series_instance_uid.clone(),
                    series.modality.clone(),
                    series.series_description.clone(),
                    false,
                    true,
                );
                tree.seed_instance(
                    &study.study_instance_uid,
                    &series.series_instance_uid,
                    inst.sop_instance_uid.clone(),
                    inst.sop_class_uid.clone(),
                    inst.instance_number.clone(),
                );
                ScopeSpec::Instances(vec![(
                    study.study_instance_uid.clone(),
                    series.series_instance_uid.clone(),
                    inst.sop_instance_uid.clone(),
                    inst.sop_class_uid.clone(),
                )])
            }
        };

        let tab = CreateZipTab::new(
            context_label,
            tree,
            Arc::clone(&temp_guard),
            Arc::clone(&cancel),
            rx,
        );

        self.instance_tabs.push(ViewerTab {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: tab_label,
            detail: None,
            content: TabContent::CreateZip {
                viewer: Box::new(tab),
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;

        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            run_scope_fetch(backend, scope, temp_guard, cancel, tx, ctx);
        });
    }
}
