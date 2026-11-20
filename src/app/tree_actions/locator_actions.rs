use super::super::DicomBrowserApp;

impl DicomBrowserApp {
    pub(super) fn create_dicom_locator(
        &mut self,
        pi: usize,
        si: usize,
        ri: Option<usize>,
        ii: Option<usize>,
        ctx: &egui::Context,
    ) {
        use crate::config::Connection;

        // Checked once for the whole scope: the indexing below stays in it.
        if !self.browser().has_node(pi, Some(si), ri, ii) {
            self.tree_node_gone();
            return;
        }
        let Some(study) = self.browser().study(pi, si) else {
            self.tree_node_gone();
            return;
        };
        let study_uid = study.study_instance_uid.clone();

        let nav_path = match (ri, ii) {
            (Some(ri), Some(ii)) => {
                let series = &study.series[ri];
                let sop_uid = &series.instances[ii].sop_instance_uid;
                format!(
                    "/study/{}/series/{}/instance/{}",
                    study_uid, series.series_instance_uid, sop_uid
                )
            }
            (Some(ri), None) => {
                format!(
                    "/study/{}/series/{}",
                    study_uid, study.series[ri].series_instance_uid
                )
            }
            _ => format!("/study/{}", study_uid),
        };

        let current = self.address_bar.current.clone();
        let conn = self
            .address_bar
            .history
            .iter()
            .find(|c| c.address() == current.as_str());

        let locator = match conn {
            Some(Connection::Dimse(cfg)) => {
                let scheme = if cfg.use_tls { "dimses" } else { "dimse" };
                format!("{}://{}{}", scheme, cfg.address, nav_path)
            }
            Some(Connection::DicomWeb(cfg)) => {
                format!("{}{}", cfg.address.trim_end_matches('/'), nav_path)
            }
            Some(Connection::Fhir(cfg)) => {
                format!("{}{}", cfg.address.trim_end_matches('/'), nav_path)
            }
            Some(Connection::FileSystem(cfg)) => {
                format!(
                    "dicomfile://{}{}",
                    cfg.address.trim_end_matches('/'),
                    nav_path
                )
            }
            None => format!("{}{}", current.trim_end_matches('/'), nav_path),
        };

        ctx.copy_text(locator.clone());
        self.status = format!("Copied DicomLocator: {}", locator);
    }

    pub(super) fn create_file_locator(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let (Some(study), Some(series), Some(instance)) = (
            self.browser().study(pi, si),
            self.browser().series(pi, si, ri),
            self.browser().instance(pi, si, ri, ii),
        ) else {
            self.tree_node_gone();
            return;
        };

        let Some(backend) = self.browser().backend.as_ref() else {
            return;
        };

        match backend.get_instance(
            &study.study_instance_uid,
            &series.series_instance_uid,
            &instance.sop_instance_uid,
            &instance.sop_class_uid,
        ) {
            Ok(path) => {
                let locator = format!("file://{}", path.display());
                ctx.copy_text(locator.clone());
                self.status = format!("Copied FileLocator: {}", locator);
            }
            Err(e) => {
                self.status = format!("Failed to get file path: {e}");
            }
        }
    }

    /// Open the instance's containing folder in the OS file manager with the
    /// file selected.
    ///
    /// Resolved the same way as [`Self::create_file_locator`]: `get_instance`
    /// on a filesystem backend is a point lookup in the cache DB plus an
    /// existence check, so running it on the UI thread costs no more than the
    /// path-copy command next to it in the menu. It is the existence check
    /// that makes the error path matter — the index can name a file that has
    /// since been moved or deleted, and revealing nothing silently would look
    /// like the command did not work.
    pub(super) fn reveal_instance_in_file_manager(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
    ) {
        let (Some(study), Some(series), Some(instance)) = (
            self.browser().study(pi, si),
            self.browser().series(pi, si, ri),
            self.browser().instance(pi, si, ri, ii),
        ) else {
            self.tree_node_gone();
            return;
        };

        let Some(backend) = self.browser().backend.as_ref() else {
            return;
        };

        let path = match backend.get_instance(
            &study.study_instance_uid,
            &series.series_instance_uid,
            &instance.sop_instance_uid,
            &instance.sop_class_uid,
        ) {
            Ok(path) => path,
            Err(e) => {
                self.status = format!("Failed to get file path: {e}");
                return;
            }
        };

        match crate::reveal::reveal_in_file_manager(&path) {
            Ok(()) => self.status = format!("Showing {}", path.display()),
            Err(e) => self.status = e,
        }
    }
}
