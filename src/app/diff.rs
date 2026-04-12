use std::sync::Arc;

use dicom_object::open_file as dicom_open_file;

use crate::ui::diff_viewer::DicomDiffViewer;

use super::DicomBrowserApp;
use super::types::{DiffSelection, TabContent, TaskResult, ViewerTab};

impl DicomBrowserApp {
    pub(super) fn make_diff_selection(&self, pi: usize, si: usize, ri: usize, ii: usize) -> DiffSelection {
        let study = &self.patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        DiffSelection {
            study_uid: study.study_instance_uid.clone(),
            series_uid: series.series_instance_uid.clone(),
            sop_uid: instance.sop_instance_uid.clone(),
            sop_class_uid: instance.sop_class_uid.clone(),
            label: format!("{} #{}", series.modality, instance.instance_number),
        }
    }

    pub(super) fn find_diff_selection_by_sop_uid(&self, sop_uid: &str) -> Option<DiffSelection> {
        self.patients.iter().find_map(|patient| {
            patient.studies.iter().find_map(|study| {
                study.series.iter().find_map(|series| {
                    series.instances.iter().find_map(|instance| {
                        (instance.sop_instance_uid == sop_uid).then(|| DiffSelection {
                            study_uid: study.study_instance_uid.clone(),
                            series_uid: series.series_instance_uid.clone(),
                            sop_uid: instance.sop_instance_uid.clone(),
                            sop_class_uid: instance.sop_class_uid.clone(),
                            label: format!("{} #{}", series.modality, instance.instance_number),
                        })
                    })
                })
            })
        })
    }

    pub(super) fn open_diff_tab_with_left_path(
        &mut self,
        left_uid: String,
        left_path: std::path::PathBuf,
        right: DiffSelection,
        ctx: &egui::Context,
    ) {
        let Some(backend) = self.backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };

        if left_uid == right.sop_uid {
            self.status = "Diff requires two different instances".to_owned();
            return;
        }

        if let Some(idx) = self.instance_tabs.iter().position(|tab| {
            matches!(
                &tab.content,
                TabContent::Diff {
                    left_sop_uid,
                    right_sop_uid,
                    ..
                } if *left_sop_uid == left_uid && *right_sop_uid == right.sop_uid
            )
        }) {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
            return;
        }

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "DIFF".to_owned(),
            content: TabContent::Diff {
                left_sop_uid: left_uid.clone(),
                right_sop_uid: right.sop_uid.clone(),
                viewer: None,
                loading: true,
                error: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_instance_viewer = true;
        self.show_query_attrs = false;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(backend);
        std::thread::spawn(move || {
            let right_path = backend.get_instance(
                &right.study_uid,
                &right.series_uid,
                &right.sop_uid,
                &right.sop_class_uid,
            );
            match right_path {
                Ok(right_path) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path,
                        right_path,
                        result: Ok(()),
                    });
                }
                Err(e) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path: std::path::PathBuf::new(),
                        right_path: std::path::PathBuf::new(),
                        result: Err(format!("Could not retrieve selected instance: {e}")),
                    });
                }
            }
            ctx.request_repaint();
        });

        self.status = format!("Preparing diff against open file: {}", right.label);
    }

    pub(super) fn open_diff_tab(
        &mut self,
        left: DiffSelection,
        right: DiffSelection,
        ctx: &egui::Context,
    ) {
        let Some(backend) = self.backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };

        if left.sop_uid == right.sop_uid {
            self.status = "Diff requires two different instances".to_owned();
            return;
        }

        if let Some(idx) = self.instance_tabs.iter().position(|tab| {
            matches!(
                &tab.content,
                TabContent::Diff {
                    left_sop_uid,
                    right_sop_uid,
                    ..
                } if *left_sop_uid == left.sop_uid && *right_sop_uid == right.sop_uid
            )
        }) {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
            return;
        }

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "DIFF".to_owned(),
            content: TabContent::Diff {
                left_sop_uid: left.sop_uid.clone(),
                right_sop_uid: right.sop_uid.clone(),
                viewer: None,
                loading: true,
                error: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_instance_viewer = true;
        self.show_query_attrs = false;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(backend);
        std::thread::spawn(move || {
            let left_path = backend.get_instance(
                &left.study_uid,
                &left.series_uid,
                &left.sop_uid,
                &left.sop_class_uid,
            );
            let right_path = backend.get_instance(
                &right.study_uid,
                &right.series_uid,
                &right.sop_uid,
                &right.sop_class_uid,
            );

            match (left_path, right_path) {
                (Ok(left_path), Ok(right_path)) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path,
                        right_path,
                        result: Ok(()),
                    });
                }
                (Err(e), _) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path: std::path::PathBuf::new(),
                        right_path: std::path::PathBuf::new(),
                        result: Err(format!("Could not retrieve file A: {e}")),
                    });
                }
                (_, Err(e)) => {
                    let _ = tx.send(TaskResult::DiffViewerReady {
                        tab_idx,
                        left_path: std::path::PathBuf::new(),
                        right_path: std::path::PathBuf::new(),
                        result: Err(format!("Could not retrieve file B: {e}")),
                    });
                }
            }
            ctx.request_repaint();
        });

        self.status = format!("Preparing diff: {} vs {}", left.label, right.label);
    }

    pub(super) fn sop_uid_or_path(path: &std::path::Path) -> String {
        dicom_open_file(path)
            .ok()
            .and_then(|obj| {
                obj.element_by_name("SOPInstanceUID")
                    .ok()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.into_owned())
            })
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    }

    pub(super) fn open_local_diff_files(
        &mut self,
        left_path: std::path::PathBuf,
        right_path: std::path::PathBuf,
    ) {
        let left_sop_uid = Self::sop_uid_or_path(&left_path);
        let right_sop_uid = Self::sop_uid_or_path(&right_path);

        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(
                &t.content,
                TabContent::Diff {
                    left_sop_uid: l,
                    right_sop_uid: r,
                    ..
                } if (*l == left_sop_uid && *r == right_sop_uid)
                    || (*l == right_sop_uid && *r == left_sop_uid)
            )
        }) {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
            return;
        }

        match DicomDiffViewer::from_files(&left_path, &right_path) {
            Ok(viewer) => {
                self.instance_tabs.push(ViewerTab {
                    label: "DIFF".to_owned(),
                    content: TabContent::Diff {
                        left_sop_uid,
                        right_sop_uid,
                        viewer: Some(viewer),
                        loading: false,
                        error: None,
                    },
                });
                self.active_tab = self.instance_tabs.len() - 1;
                self.show_instance_viewer = true;
                self.show_query_attrs = false;
                self.status = format!(
                    "Opened diff: {} vs {}",
                    left_path.display(),
                    right_path.display()
                );
            }
            Err(e) => {
                self.status = format!("Could not open dropped files for diff: {e}");
            }
        }
    }
}
