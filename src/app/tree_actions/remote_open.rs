use std::sync::Arc;

use crate::backend;
use crate::dicomhelper::raw_bytes::RawInstance;
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::mpr_viewer::{LoadedInstanceRef, MprViewer};
use crate::ui::sr_viewer::SrViewer;

use super::super::DicomBrowserApp;
use super::super::reg_worker::load_registration;
use super::super::types::{
    DiffSelection, SpecializedViewAction, TabContent, TaskResult, ViewerTabInit,
};
use super::viewer_open::patient_info_of;

/// Retrieve an instance for a viewer tab together with its encoded bytes,
/// cut for keeping (plan-74). Runs on the worker: the cut scans the bytes.
pub(in crate::app) fn retrieve_for_view(
    backend: &dyn backend::DicomBackend,
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
) -> (
    Result<dicom_object::DefaultDicomObject, backend::BackendError>,
    Option<RawInstance>,
) {
    match backend.get_instance_object_raw(study_uid, series_uid, sop_uid, sop_class_uid) {
        Ok((obj, raw)) => (Ok(obj), raw.map(RawInstance::into_kept)),
        Err(e) => (Err(e), None),
    }
}

impl DicomBrowserApp {
    pub(in crate::app) fn find_instance_indices_by_selection(
        &self,
        selection: &DiffSelection,
    ) -> Option<(usize, usize, usize, usize)> {
        for (pi, patient) in self.browser_tabs[self.active_browser]
            .patients
            .iter()
            .enumerate()
        {
            for (si, study) in patient.studies.iter().enumerate() {
                if study.study_instance_uid != selection.study_uid {
                    continue;
                }
                for (ri, series) in study.series.iter().enumerate() {
                    if series.series_instance_uid != selection.series_uid {
                        continue;
                    }
                    if let Some(ii) = series
                        .instances
                        .iter()
                        .position(|inst| inst.sop_instance_uid == selection.sop_uid)
                    {
                        return Some((pi, si, ri, ii));
                    }
                }
            }
        }
        None
    }

    pub(in crate::app) fn find_instance_indices_by_sop_uid(
        &self,
        sop_uid: &str,
    ) -> Option<(usize, usize, usize, usize)> {
        for (pi, patient) in self.browser_tabs[self.active_browser]
            .patients
            .iter()
            .enumerate()
        {
            for (si, study) in patient.studies.iter().enumerate() {
                for (ri, series) in study.series.iter().enumerate() {
                    if let Some(ii) = series
                        .instances
                        .iter()
                        .position(|inst| inst.sop_instance_uid == sop_uid)
                    {
                        return Some((pi, si, ri, ii));
                    }
                }
            }
        }
        None
    }

    pub(super) fn open_remote_instance_view(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let study = &patient.studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        let sop_uid = instance.sop_instance_uid.clone();
        let sop_class_uid = instance.sop_class_uid.clone();
        let modality = series.modality.clone();
        let series_desc = series.series_description.clone();
        let inst_num = instance.instance_number.clone();

        let already_open = self.instance_tabs.iter().position(|t| {
            matches!(
                &t.content,
                TabContent::Attribute { sop_uid: u, .. }
                    | TabContent::StructuredReport { sop_uid: u, .. }
                    | TabContent::EncapsulatedPdf { sop_uid: u, .. }
                    if *u == sop_uid
            )
        });
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }
        // By SOP Class: an Encapsulated PDF's modality is not reliable
        // (plan-63 §2).
        if crate::dicomhelper::encapsulated_doc::is_encapsulated_pdf(&sop_class_uid, None) {
            self.open_remote_pdf_view(pi, si, ri, ii, ctx);
            return;
        }

        let (tab_idx, tab_id) = if backend::is_structured_report(&modality) {
            self.push_tab(ViewerTabInit {
                origin_address: self.active_origin_address(),
                group: self.patient_group(pi),
                label: modality.clone(),
                detail: None,
                content: TabContent::StructuredReport {
                    sop_uid: sop_uid.clone(),
                    diff_source: self.make_diff_source(pi, si, ri, ii),
                    viewer: SrViewer::default(),
                    loading: true,
                },
            })
        } else {
            self.push_tab(ViewerTabInit {
                origin_address: self.active_origin_address(),
                group: self.patient_group(pi),
                label: modality.clone(),
                detail: None,
                content: TabContent::Attribute {
                    sop_uid: sop_uid.clone(),
                    path: std::path::PathBuf::new(),
                    diff_source: self.make_diff_source(pi, si, ri, ii),
                    specialized_view: SpecializedViewAction::for_instance(
                        &modality,
                        &sop_class_uid,
                    ),
                    viewer: Box::new(AttributeEditorDialog::default()),
                    loading: true,
                    edit: self.edit_target_of(self.active_browser),
                },
            })
        };

        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        // Only an attribute tab is edited; an SR tab ignores the path.
        let edit_store = self.browser_tabs[self.active_browser].edit_backend.clone();
        std::thread::spawn(move || {
            let (result, raw) =
                retrieve_for_view(&*backend, &study_uid, &series_uid, &sop_uid, &sop_class_uid);
            let edit_path = crate::app::attr_edit::locate_for_edit(
                edit_store.as_ref(),
                &study_uid,
                &series_uid,
                &sop_uid,
            );
            let _ = tx.send(TaskResult::InstanceFileReady {
                series_desc,
                inst_num,
                tab_id,
                result,
                edit_path,
                raw,
            });
            ctx.request_repaint();
        });
    }

    pub(in crate::app) fn open_remote_structured_report_view(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        let sop_uid = instance.sop_instance_uid.clone();
        let sop_class_uid = instance.sop_class_uid.clone();
        let series_desc = series.series_description.clone();
        let inst_num = instance.instance_number.clone();

        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::StructuredReport { sop_uid: u, .. } if *u == sop_uid)
        }) {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: series.modality.clone(),
            detail: None,
            content: TabContent::StructuredReport {
                sop_uid: sop_uid.clone(),
                diff_source: self.make_diff_source(pi, si, ri, ii),
                viewer: SrViewer::default(),
                loading: true,
            },
        });

        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        std::thread::spawn(move || {
            let result =
                backend.get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid);
            let _ = tx.send(TaskResult::InstanceFileReady {
                series_desc,
                inst_num,
                tab_id,
                result,
                edit_path: None,
                raw: None,
            });
            ctx.request_repaint();
        });
    }

    pub(in crate::app) fn open_remote_registration_view(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let study = &patient.studies[si];
        let series = &study.series[ri];
        let inst = &series.instances[ii];

        let sop_uid = inst.sop_instance_uid.clone();
        let sop_class_uid = inst.sop_class_uid.clone();
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        self.open_registration_view_by_uid(pi, study_uid, series_uid, sop_uid, sop_class_uid, ctx);
    }

    /// Open a Spatial Registration addressed by UIDs rather than tree indices —
    /// the Series Overview's registration view links REG instances whose series
    /// the tree has never listed instances for (plan-44). `pi` indexes the
    /// active browser tab's patients.
    pub(in crate::app) fn open_registration_view_by_uid(
        &mut self,
        pi: usize,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        ctx: &egui::Context,
    ) {
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let Some(patient) = self.browser_tabs[self.active_browser].patients.get(pi) else {
            return;
        };

        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Mpr { reg_sop_uid: Some(u), .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let mut mpr_viewer = MprViewer::new(patient_info_of(patient));
        // Record the REG object's own identity as a loaded source instance so a
        // workspace save can recover its study/SOP-class UIDs (which are moved
        // into the worker below and otherwise not retained on the tab).
        mpr_viewer.loaded_instances.push(LoadedInstanceRef {
            label: "REG".to_owned(),
            modality: "REG".to_owned(),
            study_uid: study_uid.clone(),
            series_uid: series_uid.clone(),
            sop_uid: sop_uid.clone(),
            sop_class_uid: sop_class_uid.clone(),
        });

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: "REG".to_owned(),
            detail: None,
            content: TabContent::Mpr {
                series_uid: series_uid.clone(),
                viewer: Box::new(mpr_viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: Some(sop_uid.clone()),
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        let patients = self.browser_tabs[self.active_browser].patients.clone();
        std::thread::spawn(move || {
            load_registration(
                backend,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
                patients,
                tab_id,
                tx,
                ctx,
            );
        });
    }
}
