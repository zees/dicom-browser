//! "Extract Data…" on a study or series node: open the extraction tab.

use super::super::DicomBrowserApp;

impl DicomBrowserApp {
    pub(super) fn open_extract_data_study(&mut self, pi: usize, si: usize) {
        let Some(study) = self.browser().study(pi, si) else {
            self.tree_node_gone();
            return;
        };
        let label = format!("{} – {}", study.study_date, study.study_description);
        let tab = crate::ui::extract_data_tab::ExtractDataTab::new(
            crate::model::extract_data::ExtractionScope::Study { pi, si },
            label.clone(),
        );
        self.push_tab(crate::app::types::ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label,
            detail: None,
            content: crate::app::types::TabContent::ExtractData {
                viewer: Box::new(tab),
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }

    pub(super) fn open_extract_data_series(&mut self, pi: usize, si: usize, ri: usize) {
        let Some(series) = self.browser().series(pi, si, ri) else {
            self.tree_node_gone();
            return;
        };
        let label = format!(
            "{} [{}] {}",
            series.modality, series.series_number, series.series_description
        );
        let tab = crate::ui::extract_data_tab::ExtractDataTab::new(
            crate::model::extract_data::ExtractionScope::Series { pi, si, ri },
            label.clone(),
        );
        self.push_tab(crate::app::types::ViewerTabInit {
            origin_address: self.active_origin_address(),
            group: self.patient_group(pi),
            label,
            detail: None,
            content: crate::app::types::TabContent::ExtractData {
                viewer: Box::new(tab),
            },
        });
        self.active_tab = self.instance_tabs.len() - 1;
        self.show_viewer = true;
    }
}
