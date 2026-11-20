use std::sync::Arc;

use crate::backend;
use crate::dicomhelper::raw_bytes::RawInstance;
use crate::ui::attribute_editor::AttributeEditorDialog;
use crate::ui::mpr_viewer::{LoadedInstanceRef, MprViewer};
use crate::ui::sr_viewer::SrViewer;

use super::super::DicomBrowserApp;
use super::super::reg_worker::load_registration;
use super::super::types::{
    DiffSelection, DiffSource, SpecializedViewAction, TabContent, TaskResult, ViewerTabInit,
};
use super::viewer_open::patient_info_of;

/// Retrieve an instance for a viewer tab together with its encoded bytes,
/// cut for keeping (plan-74). Runs on the worker: the cut scans the bytes.
pub(in crate::app) fn retrieve_for_view(
    backend: &dyn backend::DicomBackend,
    instance: &backend::InstanceRef,
) -> (
    Result<dicom_object::DefaultDicomObject, backend::BackendError>,
    Option<RawInstance>,
) {
    match backend.get_instance_object_raw(
        &instance.study_uid,
        &instance.series_uid,
        &instance.sop_uid,
        &instance.sop_class_uid,
    ) {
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
                if study.study_instance_uid != selection.instance.study_uid {
                    continue;
                }
                for (ri, series) in study.series.iter().enumerate() {
                    if series.series_instance_uid != selection.instance.series_uid {
                        continue;
                    }
                    if let Some(ii) = series
                        .instances
                        .iter()
                        .position(|inst| inst.sop_instance_uid == selection.instance.sop_uid)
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
        let target = self.tree_instance_ref(pi, si, ri, ii);
        let patient = &self.browser_tabs[self.active_browser].patients[pi];
        let study = &patient.studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        let sop_uid = target.sop_uid.clone();
        let sop_class_uid = target.sop_class_uid.clone();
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
            let (result, raw) = retrieve_for_view(&*backend, &target);
            let edit_path = crate::app::attr_edit::locate_for_edit(edit_store.as_ref(), &target);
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
        let target = self.tree_instance_ref(pi, si, ri, ii);
        let sop_uid = target.sop_uid.clone();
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
            let result = backend.get_object(&target);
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
        let reg = self.tree_instance_ref(pi, si, ri, ii);
        self.open_registration_view_by_uid(pi, reg, ctx);
    }

    /// Open a Spatial Registration addressed by UIDs rather than tree indices —
    /// the Series Overview's registration view links REG instances whose series
    /// the tree has never listed instances for (plan-44). `pi` indexes the
    /// active browser tab's patients.
    pub(in crate::app) fn open_registration_view_by_uid(
        &mut self,
        pi: usize,
        reg: backend::InstanceRef,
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
            |t| matches!(&t.content, TabContent::Mpr { reg_sop_uid: Some(u), .. } if *u == reg.sop_uid),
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
        mpr_viewer
            .loaded_instances
            .push(LoadedInstanceRef::of_modality("REG", reg.clone()));

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: "REG".to_owned(),
            detail: None,
            content: TabContent::Mpr {
                series_uid: reg.series_uid.clone(),
                viewer: Box::new(mpr_viewer),
                loading: true,
                total_frames: 0,
                retrieved_instances: 0,
                total_instances: 0,
                reg_sop_uid: Some(reg.sop_uid.clone()),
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
            load_registration(backend, reg, patients, tab_id, tx, ctx);
        });
    }
}

impl DicomBrowserApp {
    pub(super) fn view_instance_attributes(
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

        let target = crate::backend::InstanceRef::new(
            &study.study_instance_uid,
            &series.series_instance_uid,
            &instance.sop_instance_uid,
            &instance.sop_class_uid,
        );
        let sop_uid = target.sop_uid.clone();
        let series_desc = series.series_description.clone();
        let inst_num = instance.instance_number.clone();
        let modality = series.modality.clone();

        // Deduplicate: if an Attribute tab for this SOP is already open, focus it.
        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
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
                    &target.sop_class_uid,
                ),
                viewer: Box::new(AttributeEditorDialog::default()),
                loading: true,
                edit: self.edit_target_of(self.active_browser),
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
        let edit_store = self.browser_tabs[self.active_browser].edit_backend.clone();
        std::thread::spawn(move || {
            let (result, raw) = retrieve_for_view(&*backend, &target);
            let edit_path = crate::app::attr_edit::locate_for_edit(edit_store.as_ref(), &target);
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

    pub(super) fn open_instance_attributes_by_uid(
        &mut self,
        pi: usize,
        target: crate::backend::InstanceRef,
        modality: String,
        ctx: &egui::Context,
    ) {
        let sop_uid = target.sop_uid.clone();
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }

        let already_open = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid),
        );
        if let Some(idx) = already_open {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let diff_label = {
            let tail_start = sop_uid.len().saturating_sub(8);
            format!("{} …{}", modality, &sop_uid[tail_start..])
        };

        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label: modality.clone(),
            detail: None,
            content: TabContent::Attribute {
                sop_uid: sop_uid.clone(),
                path: std::path::PathBuf::new(),
                diff_source: DiffSource::Remote {
                    selection: DiffSelection {
                        instance: target.clone(),
                        label: diff_label,
                    },
                    backend: Arc::clone(
                        self.browser_tabs[self.active_browser]
                            .backend
                            .as_ref()
                            .unwrap(),
                    ),
                    group: self.patient_group(pi),
                },
                specialized_view: SpecializedViewAction::for_instance(
                    &modality,
                    &target.sop_class_uid,
                ),
                viewer: Box::new(AttributeEditorDialog::default()),
                loading: true,
                edit: self.edit_target_of(self.active_browser),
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
        let edit_store = self.browser_tabs[self.active_browser].edit_backend.clone();
        let series_desc = modality.clone();
        std::thread::spawn(move || {
            let (result, raw) = retrieve_for_view(&*backend, &target);
            let edit_path = crate::app::attr_edit::locate_for_edit(edit_store.as_ref(), &target);
            let _ = tx.send(TaskResult::InstanceFileReady {
                series_desc,
                inst_num: String::new(),
                tab_id,
                result,
                edit_path,
                raw,
            });
            ctx.request_repaint();
        });
    }

    pub(super) fn navigate_to_sop(
        &mut self,
        sop_uid: String,
        study_uid: String,
        series_uid: String,
        ctx: &egui::Context,
    ) {
        use crate::app::types::PendingNavigation;
        // Fast path: instance is already in the in-memory tree.
        let mut found = false;
        'outer: for (pi, patient) in self.browser_tabs[self.active_browser]
            .patients
            .iter()
            .enumerate()
        {
            for (si, study) in patient.studies.iter().enumerate() {
                for (ri, series) in study.series.iter().enumerate() {
                    for (ii, inst) in series.instances.iter().enumerate() {
                        if inst.sop_instance_uid == sop_uid {
                            self.browser_tabs[self.active_browser].selection =
                                crate::ui::tree_view::TreeSelection {
                                    patient_idx: Some(pi),
                                    study_idx: Some(si),
                                    series_idx: Some(ri),
                                    instance_idx: Some(ii),
                                };
                            self.browser_tabs[self.active_browser]
                                .tree_state
                                .patients_open[pi] = true;
                            self.browser_tabs[self.active_browser]
                                .tree_state
                                .studies_open[pi][si] = true;
                            self.browser_tabs[self.active_browser]
                                .tree_state
                                .series_open[pi][si][ri] = true;
                            self.browser_tabs[self.active_browser]
                                .tree_state
                                .scroll_to_selection = crate::ui::tree_view::PendingScroll::Center;
                            self.browser_tabs[self.active_browser]
                                .tree_state
                                .refs_open
                                .insert((pi, si, ri, ii), true);
                            found = true;
                            break 'outer;
                        }
                    }
                }
            }
        }
        // Slow path: series not yet loaded – resolve study/series UIDs and hand
        // off to pending navigation, which lazily opens study → series → instances.
        if !found {
            // study/series UIDs may be empty when not encoded in the reference
            // sequence; look them up from the local DB in that case.
            let (resolved_study, resolved_series) = if !study_uid.is_empty() {
                (study_uid, (!series_uid.is_empty()).then_some(series_uid))
            } else if let Some(rb) = self.browser_tabs[self.active_browser]
                .reference_backend
                .as_ref()
            {
                match rb.study_series_for_sop(&sop_uid) {
                    Ok(Some((s, r))) => (s, Some(r)),
                    _ => (String::new(), None),
                }
            } else {
                (String::new(), None)
            };

            if !resolved_study.is_empty() {
                self.browser_tabs[self.active_browser].pending_navigation =
                    Some(PendingNavigation::Remote {
                        study_uid: Some(resolved_study),
                        series_uid: resolved_series,
                        sop_uid: Some(sop_uid),
                    });
                // Kick off the first step immediately rather than waiting for
                // the next background-task completion.
                self.try_progress_pending_navigation(self.active_browser, ctx);
            }
        }
    }
}
