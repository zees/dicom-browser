use dicom_object::open_file as dicom_open_file;

use crate::ui::attribute_editor::AttributeEditorDialog;

use super::DicomBrowserApp;
use super::types::{TabContent, ViewerTab};

impl DicomBrowserApp {
    pub(super) fn open_local_instance_file(&mut self, path: std::path::PathBuf) {
        let obj = dicom_open_file(&path).ok();
        let sop_uid = obj
            .as_ref()
            .and_then(|o| {
                o.element_by_name("SOPInstanceUID")
                    .ok()
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.into_owned())
            })
            .unwrap_or_else(|| path.to_string_lossy().into_owned());

        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::Attribute { sop_uid: u, .. } if *u == sop_uid)
        }) {
            self.active_tab = idx;
            self.show_instance_viewer = true;
            self.show_query_attrs = false;
            return;
        }

        let mut viewer = AttributeEditorDialog::default();
        match obj {
            Some(o) => viewer.open_object(path.clone(), o),
            None => viewer.open_file(&path),
        }
        self.instance_tabs.push(ViewerTab {
            label: "FS".to_owned(),
            content: TabContent::Attribute {
                sop_uid,
                path,
                viewer,
                loading: false,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_instance_viewer = true;
        self.show_query_attrs = false;
    }

    pub(super) fn process_local_paths(&mut self, local_paths: Vec<std::path::PathBuf>) {
        if local_paths.is_empty() {
            self.status = "Input ignored: no local filesystem path provided".to_owned();
            return;
        }

        if local_paths.len() == 2 {
            let left = local_paths[0].clone();
            let right = local_paths[1].clone();

            if !left.exists() || !right.exists() {
                self.status = "Input ignored: one or more paths do not exist".to_owned();
                return;
            }
            if !left.is_file() || !right.is_file() {
                self.status = "Input ignored: diff requires two files".to_owned();
                return;
            }

            self.open_local_diff_files(left, right);
            return;
        }

        if local_paths.len() != 1 {
            self.status = "Input ignored: provide one file/folder or exactly two files".to_owned();
            return;
        }

        let path = local_paths[0].clone();
        if !path.exists() {
            self.status = format!("Input ignored: path does not exist: {}", path.display());
            return;
        }

        let path_text = path.to_string_lossy().into_owned();
        self.address_bar.current = path_text.clone();
        self.address_bar.editing = path_text.clone();
        self.address_bar.search.clear();
        if !self.address_bar.history.iter().any(|c| c.address() == path_text) {
            self.address_bar.history.insert(0, crate::backend::default_connection_for_address(&path_text));
            self.address_bar.history.truncate(20);
        }

        self.connect_to_address();
    }

    pub(super) fn handle_os_drop(&mut self, ctx: &egui::Context) {
        let dropped_files = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped_files.is_empty() {
            return;
        }

        let dropped_paths: Vec<std::path::PathBuf> = dropped_files
            .into_iter()
            .filter_map(|file| file.path)
            .collect();
        self.process_local_paths(dropped_paths);
    }
}
