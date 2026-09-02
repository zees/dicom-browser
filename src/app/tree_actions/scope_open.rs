//! Opening a scope-fetch tab: the part *Create Zip file…* and *Anonymize…*
//! share.
//!
//! Both take a tree scope (Patient / Study / Series / Instance), seed a
//! [`ScopeTree`] from what the browser already knows, derive a [`ScopeSpec`] for
//! the rest, and start [`run_scope_fetch`] against a per-tab temp folder. Only
//! what they do with the retrieved files differs, so everything up to that point
//! lives here — the same argument plan-33 §9.1 makes for `ScopeTree` itself.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;

use crate::app::TempDirGuard;
use crate::backend::scope_fetch::{ScopeFetchMsg, ScopeSpec};
use crate::ui::scope_tree::ScopeTree;

use super::super::DicomBrowserApp;

/// Everything the caller needs to build its tab once the fetch is running.
pub(super) struct ScopeOpen {
    pub tree: ScopeTree,
    /// Short label for the tab strip, e.g. `Zip: CT Thorax`.
    pub tab_label: String,
    /// Long label shown on tab hover.
    pub context_label: String,
    pub temp_guard: Arc<TempDirGuard>,
    pub cancel: Arc<AtomicBool>,
    pub rx: Receiver<ScopeFetchMsg>,
}

impl DicomBrowserApp {
    /// Seed the scope tree, start the background query + retrieval, and hand
    /// back the pieces the tab is built from. `None` (with `self.status` set)
    /// when there is no backend or no temp folder.
    ///
    /// `prefix` labels the tab (`"Zip"`, `"Anonymize"`) and names the temp
    /// folder; `salt` is the scope tree's egui id prefix.
    // `pi`/`si`/`ri`/`ii` is the tree-scope addressing every tree action uses;
    // bundling it into a struct here alone would make this the odd one out.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_scope_fetch(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ri: Option<usize>,
        ii: Option<usize>,
        prefix: &str,
        salt: &'static str,
        ui: &mut egui::Ui,
    ) -> Option<ScopeOpen> {
        use super::super::scope_fetch_worker::run_scope_fetch;

        let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return None;
        };
        let backend = Arc::clone(backend);
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();

        // Per-tab temporary folder for retrieved instances. Wrapped in a shared
        // guard so it is removed only once both the tab and the worker have
        // released it. `cancel` lets the tab stop the worker on close.
        let temp_dir = std::env::temp_dir().join(format!(
            "dicom-browser-{}-{}",
            salt,
            uuid::Uuid::new_v4()
        ));
        if let Err(e) = std::fs::create_dir_all(&temp_dir) {
            self.status = format!("Failed to create temp folder: {e}");
            return None;
        }
        let temp_guard = Arc::new(TempDirGuard { path: temp_dir });
        let cancel = Arc::new(AtomicBool::new(false));

        let (tab_label, context_label) = match (si, ri, ii) {
            (Some(si), Some(ri), Some(ii)) => {
                let series = &patient.studies[si].series[ri];
                let inst = &series.instances[ii];
                (
                    format!("{prefix}: #{}", inst.instance_number),
                    format!(
                        "Instance #{} of [{}] {}",
                        inst.instance_number, series.modality, series.series_description
                    ),
                )
            }
            (Some(si), Some(ri), None) => {
                let series = &patient.studies[si].series[ri];
                (
                    format!(
                        "{prefix}: [{}] {}",
                        series.modality, series.series_description
                    ),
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
                    format!("{prefix}: {}", study.study_description),
                    format!("Study {} – {}", study.study_date, study.study_description),
                )
            }
            _ => (
                format!("{prefix}: {patient_name}"),
                format!("Patient {patient_name} [{patient_id}]"),
            ),
        };

        let (tx, rx) = std::sync::mpsc::channel::<ScopeFetchMsg>();
        let mut tree = ScopeTree::new(patient_name, patient_id, salt);

        // Seed the initial tree from the in-memory model and build the worker
        // scope. Levels above the chosen scope are seeded closed and not
        // loading; the chosen level and everything below it is queried.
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

        let worker_guard = Arc::clone(&temp_guard);
        let worker_cancel = Arc::clone(&cancel);
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            run_scope_fetch(backend, scope, worker_guard, worker_cancel, tx, ctx);
        });

        Some(ScopeOpen {
            tree,
            tab_label,
            context_label,
            temp_guard,
            cancel,
            rx,
        })
    }
}
