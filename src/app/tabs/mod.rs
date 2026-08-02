// The per-area title tab and the loading spinner are part of the shared tab
// visual toolkit; re-export them so existing `super::tabs::` call sites keep
// working.
pub(super) use crate::ui::tab_strip::{area_title_tab, show_loading_spinner};

mod browser_tab_strip;
mod instance_tab_strip;
mod patient_tab_strip;
mod structure_tab_strip;
mod tab_content_view;

pub(in crate::app) use browser_tab_strip::{BrowserTabAction, show_browser_tab_strip};
pub(in crate::app) use instance_tab_strip::{TabAction, show_instance_tabs};
pub(in crate::app) use patient_tab_strip::{
    PatientTabAction, ViewerGroup, derive_groups, show_patient_tab_strip,
};
pub(in crate::app) use structure_tab_strip::{StructureTabAction, show_structure_tab_strip};
