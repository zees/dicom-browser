//! "Extract Data…" on a study or series node: open the extraction tab.

use crate::model::extract_data::ExtractionScope;

use super::super::DicomBrowserApp;

impl DicomBrowserApp {
    pub(super) fn open_extract_data_study(&mut self, pi: usize, si: usize) {
        let Some(study) = self.browser().study(pi, si) else {
            self.tree_node_gone();
            return;
        };
        let label = format!("{} – {}", study.study_date, study.study_description);
        let scope = ExtractionScope::Study {
            study_uid: study.study_instance_uid.clone(),
        };
        self.open_extract_data_tab(pi, scope, label);
    }

    pub(super) fn open_extract_data_series(&mut self, pi: usize, si: usize, ri: usize) {
        let (Some(study), Some(series)) = (
            self.browser().study(pi, si),
            self.browser().series(pi, si, ri),
        ) else {
            self.tree_node_gone();
            return;
        };
        let label = format!(
            "{} [{}] {}",
            series.modality, series.series_number, series.series_description
        );
        let scope = ExtractionScope::Series {
            study_uid: study.study_instance_uid.clone(),
            series_uid: series.series_instance_uid.clone(),
        };
        self.open_extract_data_tab(pi, scope, label);
    }

    /// Open the tab on `scope`, bound to the active browser tab's backend.
    /// `pi` is used now, for the tab's patient group, and not kept.
    fn open_extract_data_tab(&mut self, pi: usize, scope: ExtractionScope, label: String) {
        let Some(backend) = self.browser().backend.clone() else {
            self.status = "Extract Data: no active backend.".to_owned();
            return;
        };
        let tab = crate::ui::extract_data_tab::ExtractDataTab::new(scope, label.clone());
        self.push_tab(crate::app::types::ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label,
            detail: None,
            content: crate::app::types::TabContent::ExtractData {
                viewer: Box::new(tab),
                backend,
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }
}
