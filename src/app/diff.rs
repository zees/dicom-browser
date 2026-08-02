use std::sync::Arc;

use dicom_object::DefaultDicomObject;
use dicom_object::open_file as dicom_open_file;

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
        let tab = &self.browser_tabs[self.active_browser];
        let study = &tab.patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];
        // Include the connection name so cross-backend diff headers show where
        // each side came from.
        let label = match tab.connection.as_ref().and_then(|c| c.name()) {
            Some(name) => format!(
                "{} #{} @ {}",
                series.modality, instance.instance_number, name
            ),
            None => format!("{} #{}", series.modality, instance.instance_number),
        };
        DiffSelection {
            study_uid: study.study_instance_uid.clone(),
            series_uid: series.series_instance_uid.clone(),
            sop_uid: instance.sop_instance_uid.clone(),
            sop_class_uid: instance.sop_class_uid.clone(),
            label,
        }
    }

    /// A remote diff source for a tree instance in the active browser tab,
    /// carrying that tab's backend so the instance can be fetched later even
    /// if another tab is active by then.
    pub(super) fn make_diff_source(
        &self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    ) -> DiffSource {
        DiffSource::Remote {
            selection: self.make_diff_selection(pi, si, ri, ii),
            backend: Arc::clone(
                self.browser_tabs[self.active_browser]
                    .backend
                    .as_ref()
                    .expect("tree instances exist only with a connected backend"),
            ),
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

    /// Whether two diff sources denote the very same copy of an instance —
    /// same SOP on the same backend, or the same local file. A matching SOP
    /// Instance UID alone is not enough: the same UID fetched from two
    /// different servers (or a file vs. a server) is exactly what one diffs to
    /// check reconciliation changes.
    fn is_same_instance_copy(left: &DiffSource, right: &DiffSource) -> bool {
        if left.sop_uid() != right.sop_uid() {
            return false;
        }
        match (left, right) {
            (DiffSource::Remote { backend: a, .. }, DiffSource::Remote { backend: b, .. }) => {
                Arc::ptr_eq(a, b)
            }
            (DiffSource::Local { path: a, .. }, DiffSource::Local { path: b, .. }) => a == b,
            _ => false,
        }
    }

    pub(super) fn open_diff_between(
        &mut self,
        left: DiffSource,
        right: DiffSource,
        ctx: &egui::Context,
    ) {
        let left_uid = left.sop_uid().to_owned();
        let right_uid = right.sop_uid().to_owned();

        if Self::is_same_instance_copy(&left, &right) {
            self.status =
                "Diff requires two different instances (this is the same copy on the same source)"
                    .to_owned();
            return;
        }

        // Focus an already-open diff of the same pair. Same-UID diffs (the
        // cross-server reconciliation case) are skipped here: the UID pair
        // alone cannot tell which servers the sides came from, so always open
        // a fresh tab for those.
        if left_uid != right_uid
            && let Some(idx) = self.instance_tabs.iter().position(|tab| {
                matches!(
                    &tab.content,
                    TabContent::Diff {
                        left_sop_uid,
                        right_sop_uid,
                        ..
                    } if *left_sop_uid == left_uid && *right_sop_uid == right_uid
                )
            })
        {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            origin_address: self.active_origin_address(),
            label: "DIFF".to_owned(),
            detail: None,
            content: TabContent::Diff {
                left_sop_uid: left_uid.clone(),
                right_sop_uid: right_uid.clone(),
                left: left.clone(),
                right: right.clone(),
                viewer: None,
                loading: true,
                error: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let status_label = format!("Preparing diff: {} vs {}", left.label(), right.label());
        std::thread::spawn(move || {
            let result = (|| {
                let (left_label, left_obj) = load_diff_source(&left)?;
                let (right_label, right_obj) = load_diff_source(&right)?;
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
            return;
        }

        match DicomDiffViewer::from_files(&left_path, &right_path) {
            Ok(viewer) => {
                let left = DiffSource::Local {
                    sop_uid: left_sop_uid.clone(),
                    path: left_path.clone(),
                    label: left_path.to_string_lossy().into_owned(),
                };
                let right = DiffSource::Local {
                    sop_uid: right_sop_uid.clone(),
                    path: right_path.clone(),
                    label: right_path.to_string_lossy().into_owned(),
                };
                self.instance_tabs.push(ViewerTab {
                    origin_address: self.active_origin_address(),
                    label: "DIFF".to_owned(),
                    detail: None,
                    content: TabContent::Diff {
                        left_sop_uid,
                        right_sop_uid,
                        left,
                        right,
                        viewer: Some(viewer),
                        loading: false,
                        error: None,
                    },
                });
                self.active_tab = self.instance_tabs.len() - 1;
                self.show_viewer = true;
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

fn load_diff_source(source: &DiffSource) -> Result<(String, DefaultDicomObject), String> {
    match source {
        DiffSource::Remote { selection, backend } => {
            // Each side fetches from its own backend, so the two sides of a
            // diff may come from different browser tabs / servers.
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
