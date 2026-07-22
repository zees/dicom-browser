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

        let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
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
        let study = &self.browser_tabs[self.active_browser].patients[pi].studies[si];
        let series = &study.series[ri];
        let instance = &series.instances[ii];

        let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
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
}
