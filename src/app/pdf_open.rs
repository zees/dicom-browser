//! Entry points for Encapsulated PDF instances (plan-63 §6): the preview tab,
//! and *Open in PDF viewer* from a tab or straight from the tree.

use std::sync::Arc;

use crate::dicomhelper::encapsulated_doc::extract_pdf;
use crate::dicomhelper::open::open_lenient;
use crate::ui::pdf_viewer::PdfViewer;

use super::DicomBrowserApp;
use super::instance_title::instance_title;
use super::types::{
    DiffSource, PatientTag, TabContent, TabGroup, TabId, TaskResult, ViewerTabInit,
};

impl DicomBrowserApp {
    /// The preview tab of the instance at tree position `(pi, si, ri, ii)`.
    pub(in crate::app) fn open_remote_pdf_view(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        if self.browser().backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let (Some(series), Some(source)) = (
            self.browser().series(pi, si, ri),
            self.make_diff_source(pi, si, ri, ii),
        ) else {
            self.tree_node_gone();
            return;
        };
        let modality = series.modality.clone();
        self.open_pdf_view(source, modality, ctx);
    }

    /// The preview tab of the instance `source` names: fetched through its
    /// backend, or read from its file. An already open preview of the same
    /// SOP Instance is focused instead. Returns the tab, when it is one that
    /// fetches through a backend.
    pub(in crate::app) fn open_pdf_view(
        &mut self,
        source: DiffSource,
        label: String,
        ctx: &egui::Context,
    ) -> Option<TabId> {
        let (selection, backend, group) = match source {
            DiffSource::Local { path, .. } => {
                self.open_local_pdf_file(path);
                return None;
            }
            DiffSource::Remote {
                selection,
                backend,
                group,
            } => (selection, backend, group),
        };
        if let Some(idx) = self.focus_pdf_tab(&selection.instance.sop_uid) {
            return Some(self.instance_tabs[idx].id);
        }
        let (tab_idx, tab_id) = self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: group.clone(),
            label,
            detail: None,
            content: TabContent::EncapsulatedPdf {
                sop_uid: selection.instance.sop_uid.clone(),
                diff_source: DiffSource::Remote {
                    selection: selection.clone(),
                    backend: Arc::clone(&backend),
                    group,
                },
                viewer: Box::default(),
                loading: true,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;

        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = backend.get_instance_object(
                &selection.instance.study_uid,
                &selection.instance.series_uid,
                &selection.instance.sop_uid,
                &selection.instance.sop_class_uid,
            );
            let _ = tx.send(TaskResult::InstanceFileReady {
                series_desc: String::new(),
                inst_num: String::new(),
                tab_id,
                result,
                edit_path: None,
                raw: None,
            });
            ctx.request_repaint();
        });
        Some(tab_id)
    }

    /// The preview tab of a loose DICOM file (open dialog, drag & drop,
    /// command line).
    pub(super) fn open_local_pdf_file(&mut self, path: std::path::PathBuf) {
        match open_lenient(&path) {
            Ok(obj) => self.open_local_pdf_object(&path, &obj),
            Err(_) => self.status = format!("Could not parse local file: {}", path.display()),
        }
    }

    pub(super) fn open_local_pdf_object(
        &mut self,
        path: &std::path::Path,
        obj: &dicom_object::DefaultDicomObject,
    ) {
        let sop_uid = obj
            .element_by_name("SOPInstanceUID")
            .ok()
            .and_then(|e| e.to_str().ok())
            .map(|s| s.trim_end_matches('\0').trim().to_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        if self.focus_pdf_tab(&sop_uid).is_some() {
            return;
        }

        let mut viewer = PdfViewer::default();
        viewer.load_object(obj, &sop_uid);
        let title = instance_title(obj);
        let group = TabGroup::of(PatientTag::from_object(obj));
        self.push_tab(ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: group.clone(),
            label: title.label,
            detail: title.detail,
            content: TabContent::EncapsulatedPdf {
                sop_uid: sop_uid.clone(),
                diff_source: DiffSource::Local {
                    sop_uid,
                    path: path.to_path_buf(),
                    label: path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    group,
                },
                viewer: Box::new(viewer),
                loading: false,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }

    /// Focus the open preview of `sop_uid`, if there is one.
    fn focus_pdf_tab(&mut self, sop_uid: &str) -> Option<usize> {
        let idx = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::EncapsulatedPdf { sop_uid: u, .. } if u == sop_uid)
        })?;
        self.active_tab = idx;
        self.show_viewer = true;
        Some(idx)
    }

    /// *Open in PDF viewer* on a preview tab or an attribute tab: both hold
    /// the object already, so the file is written on the UI thread.
    pub(in crate::app) fn open_tab_pdf_externally(&mut self, tab_idx: usize) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let extracted = match &tab.content {
            TabContent::EncapsulatedPdf {
                viewer, sop_uid, ..
            } => match viewer.pdf() {
                Some(pdf) => Ok((pdf.clone(), sop_uid.clone())),
                None => Err("This tab has no document to open.".to_owned()),
            },
            TabContent::Attribute {
                viewer, sop_uid, ..
            } => match &viewer.file {
                Some(f) => extract_pdf(&f.obj).map(|pdf| (pdf, sop_uid.clone())),
                None => Err("The instance is not loaded yet.".to_owned()),
            },
            _ => return,
        };
        self.status =
            match extracted.and_then(|(pdf, sop_uid)| self.pdf_session.open(&pdf, &sop_uid)) {
                Ok(msg) => msg,
                Err(e) => format!("Open in PDF viewer: {e}"),
            };
    }

    /// *Open in PDF viewer* from the tree: no tab. A worker fetches the
    /// instance, writes the file and opens it; only the status line reports
    /// back.
    pub(in crate::app) fn open_remote_pdf_externally(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let Some(backend) = self.browser().backend.clone() else {
            self.status = "No active backend".to_owned();
            return;
        };
        let (Some(study), Some(series), Some(instance)) = (
            self.browser().study(pi, si),
            self.browser().series(pi, si, ri),
            self.browser().instance(pi, si, ri, ii),
        ) else {
            self.tree_node_gone();
            return;
        };
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        let sop_uid = instance.sop_instance_uid.clone();
        let sop_class_uid = instance.sop_class_uid.clone();
        self.status = "Fetching the PDF…".to_owned();

        let session = Arc::clone(&self.pdf_session);
        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = backend
                .get_instance_object(&study_uid, &series_uid, &sop_uid, &sop_class_uid)
                .map_err(|e| format!("Could not retrieve the instance: {e}"))
                .and_then(|obj| extract_pdf(&obj))
                .and_then(|pdf| session.open(&pdf, &sop_uid));
            let _ = tx.send(TaskResult::PdfExternalOpened { result });
            ctx.request_repaint();
        });
    }
}
