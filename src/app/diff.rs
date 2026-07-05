use std::sync::Arc;

use dicom_object::DefaultDicomObject;
use dicom_object::open_file as dicom_open_file;

use crate::backend::DicomBackend;
use crate::ui::diff_viewer::DicomDiffViewer;

use super::DicomBrowserApp;
use super::types::{DiffSelection, DiffSource, TabContent, TaskResult, ViewerTab};

impl DicomBrowserApp {
    pub(super) fn make_diff_selection(
        &self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    ) -> DiffSelection {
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

    pub(super) fn find_open_diff_source_by_sop_uid(&self, sop_uid: &str) -> Option<DiffSource> {
        self.instance_tabs
            .iter()
            .find_map(|tab| match &tab.content {
                TabContent::Attribute {
                    sop_uid: open_uid,
                    diff_source,
                    loading,
                    ..
                }
                | TabContent::StructuredReport {
                    sop_uid: open_uid,
                    diff_source,
                    loading,
                    ..
                } if !*loading && *open_uid == sop_uid => Some(diff_source.clone()),
                _ => None,
            })
    }

    pub(super) fn diff_source_for_tab(&self, tab_idx: usize) -> Option<DiffSource> {
        self.instance_tabs
            .get(tab_idx)
            .and_then(|tab| match &tab.content {
                TabContent::Attribute {
                    diff_source,
                    loading,
                    ..
                }
                | TabContent::StructuredReport {
                    diff_source,
                    loading,
                    ..
                } if !*loading => Some(diff_source.clone()),
                _ => None,
            })
    }

    pub(super) fn open_diff_between(
        &mut self,
        left: DiffSource,
        right: DiffSource,
        ctx: &egui::Context,
    ) {
        let left_uid = left.sop_uid().to_owned();
        let right_uid = right.sop_uid().to_owned();

        if left_uid == right_uid {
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
                } if *left_sop_uid == left_uid && *right_sop_uid == right_uid
            )
        }) {
            self.active_tab = idx;
            self.show_viewer = true;
            self.show_structure_view = false;
            return;
        }

        let needs_backend =
            matches!(left, DiffSource::Remote(_)) || matches!(right, DiffSource::Remote(_));
        if needs_backend && self.backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            label: "DIFF".to_owned(),
            content: TabContent::Diff {
                left_sop_uid: left_uid.clone(),
                right_sop_uid: right_uid.clone(),
                viewer: None,
                loading: true,
                error: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;
        self.show_structure_view = false;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = self.backend.as_ref().map(Arc::clone);
        let status_label = format!("Preparing diff: {} vs {}", left.label(), right.label());
        std::thread::spawn(move || {
            let result = (|| {
                let (left_label, left_obj) = load_diff_source(&left, backend.as_ref())?;
                let (right_label, right_obj) = load_diff_source(&right, backend.as_ref())?;
                Ok((left_label, left_obj, right_label, right_obj))
            })();
            let _ = tx.send(TaskResult::DiffViewerReady {
                tab_idx,
                result: Box::new(result),
            });
            ctx.request_repaint();
        });

        self.status = status_label;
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
        self.record_recent_local_file(&left_path, None);
        self.record_recent_local_file(&right_path, None);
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
            self.show_viewer = true;
            self.show_structure_view = false;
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
                self.show_viewer = true;
                self.show_structure_view = false;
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

fn load_diff_source(
    source: &DiffSource,
    backend: Option<&Arc<dyn DicomBackend>>,
) -> Result<(String, DefaultDicomObject), String> {
    match source {
        DiffSource::Remote(selection) => {
            let backend = backend.ok_or_else(|| "No active backend".to_owned())?;
            let obj = backend
                .get_instance_object(
                    &selection.study_uid,
                    &selection.series_uid,
                    &selection.sop_uid,
                    &selection.sop_class_uid,
                )
                .map_err(|e| format!("Could not retrieve {}: {e}", selection.label))?;
            Ok((selection.label.clone(), obj))
        }
        DiffSource::Local { path, label, .. } => {
            let obj = dicom_open_file(path)
                .map_err(|e| format!("Could not open {}: {e}", path.display()))?;
            Ok((label.clone(), obj))
        }
    }
}
