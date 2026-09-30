//! Open-or-focus for the combined Patient Overview tab (plan-39).
//!
//! Replaces the old "set the singleton `BrowserTab` field" trigger: the tab
//! now lives in `instance_tabs`, one per patient, so opening it for a second
//! patient can no longer discard the first's.

use std::sync::Arc;

use crate::sqlite_cache::archive_key;
use crate::ui::patient_overview::PatientOverviewTab;

use super::super::DicomBrowserApp;
use super::super::series_overview::StudyScope;
use super::super::types::{TabContent, TabGroup, ViewerTab};

/// Tab-strip label for a Patient Overview.
///
/// The strip paints `ViewerTab::label` verbatim and sizes itself from it, so a
/// "there is new data here" marker has to live in the label — the tab must
/// carry the signal while it is not the active one and its banner is unseen
/// (plan-43 §6).
pub(in crate::app) const OVERVIEW_LABEL: &str = "Overview";
pub(in crate::app) const OVERVIEW_LABEL_STALE: &str = "Overview ✚";

/// The RT Bundles state of `tab` if it is the Patient Overview for `group`
/// opened from browser tab `browser_id`.
///
/// An overview is per patient *per source*: the same patient opened from two
/// browser tabs (two folders, two archives) gets two overviews, each querying
/// its own backend. Matching on the patient alone would hand the second tree's
/// studies to the first source's backend — which does not have them.
pub(in crate::app) fn overview_rt_bundles<'a>(
    tab: &'a ViewerTab,
    group: &TabGroup,
    browser_id: u64,
) -> Option<Option<&'a crate::model::RtBundleState>> {
    match &tab.content {
        TabContent::PatientOverview {
            viewer,
            browser_id: owner,
            ..
        } if *owner == browser_id && tab.group.same_tab(group) => Some(viewer.rt_bundles.as_ref()),
        _ => None,
    }
}

impl DicomBrowserApp {
    /// The `PatientOverview` tab for the patient at `pi` in the active browser
    /// tab, if one is already open from that browser tab.
    pub(in crate::app) fn find_patient_overview_tab(&self, pi: usize) -> Option<usize> {
        let group = self.patient_group(pi);
        let browser_id = self.browser_tabs[self.active_browser].id;
        self.instance_tabs
            .iter()
            .position(|t| overview_rt_bundles(t, &group, browser_id).is_some())
    }

    /// The RT Bundles half of the patient's `PatientOverview` tab, if one is
    /// open. Used to enrich a viewer tab with data the tree action's own UIDs
    /// don't carry (the bundle's full dose list, a plan's display label, …).
    pub(in crate::app) fn rt_bundle_state_for_patient(
        &self,
        pi: usize,
    ) -> Option<&crate::model::RtBundleState> {
        let group = self.patient_group(pi);
        let browser_id = self.browser_tabs[self.active_browser].id;
        self.instance_tabs
            .iter()
            .find_map(|t| overview_rt_bundles(t, &group, browser_id).flatten())
    }

    /// The RT Bundles scan's info for the structure set `sop_uid`, if the
    /// patient's overview has scanned it. Carries the structure set's image
    /// references, which let its viewer start retrieving the images early.
    pub(in crate::app) fn rtstruct_info_for_patient(
        &self,
        pi: usize,
        sop_uid: &str,
    ) -> Option<crate::model::RtStructInfo> {
        self.rt_bundle_state_for_patient(pi)?
            .bundles
            .iter()
            .filter_map(|b| b.structure_set.as_ref())
            .find(|s| s.sop_uid == sop_uid)
            .cloned()
    }

    /// Open-or-focus the combined tab for `pi` (a tree index in the active
    /// browser tab), creating it with empty Series/RT halves if it does not
    /// exist yet. Returns the tab's index, or `None` if there is no active
    /// backend/connection/patient to open it against.
    pub(in crate::app) fn open_or_focus_patient_overview(&mut self, pi: usize) -> Option<usize> {
        if let Some(idx) = self.find_patient_overview_tab(pi) {
            self.active_tab = idx;
            self.show_viewer = true;
            return Some(idx);
        }

        let bi = self.active_browser;
        let backend = self.browser_tabs[bi].backend.as_ref().map(Arc::clone)?;
        let connection = self.browser_tabs[bi].connection.clone()?;
        let patient = self.browser_tabs[bi].patients.get(pi)?;
        let patient_id = patient.patient_id.clone();
        let browser_id = self.browser_tabs[bi].id;
        let group = self.patient_group(pi);

        let tab_idx = self.instance_tabs.len();
        self.instance_tabs.push(ViewerTab {
            origin_address: self.active_origin_address(),
            group,
            label: OVERVIEW_LABEL.to_owned(),
            detail: None,
            content: TabContent::PatientOverview {
                viewer: Box::new(PatientOverviewTab::new(patient_id)),
                backend,
                browser_id,
                archive_key: archive_key(&connection),
                series_scope: Vec::new(),
                series_refreshing: std::collections::HashSet::new(),
                stale: false,
                series_queue: None,
                series_cancel: None,
                series_pool_id: 0,
                series_reg_cancel: None,
                rt_run: None,
            },
        });
        self.active_tab = tab_idx;
        self.show_viewer = true;
        Some(tab_idx)
    }

    /// "Patient Overview" on a Patient node: open-or-focus the patient's
    /// combined tab and run both halves over every study the patient has.
    ///
    /// Both always run together. The tab shows the two panels side by side
    /// unconditionally, so triggering only one would leave the other half
    /// blank with no way for the user to tell it apart from "this patient has
    /// none" — which is why the two separate tree entries this replaces are
    /// gone.
    pub(in crate::app) fn start_patient_overview(&mut self, pi: usize, ctx: &egui::Context) {
        let bi = self.active_browser;
        let Some(patient) = self.browser_tabs[bi].patients.get(pi) else {
            return;
        };
        if patient.studies.is_empty() {
            self.status = "No studies loaded — expand the patient node first.".to_owned();
            return;
        }
        let studies: Vec<StudyScope> = patient
            .studies
            .iter()
            .map(|s| StudyScope {
                uid: s.study_instance_uid.clone(),
                description: s.study_description.clone(),
                date: s.study_date.clone(),
            })
            .collect();
        let study_uids: Vec<String> = studies.iter().map(|s| s.uid.clone()).collect();
        let n_studies = studies.len();

        let Some(tab_idx) = self.open_or_focus_patient_overview(pi) else {
            self.status = "No active backend".to_owned();
            return;
        };
        self.run_series_overview_for_tab(tab_idx, studies, ctx);
        self.run_rt_bundles_for_tab(tab_idx, study_uids, false, ctx);
        // Each half sets its own `self.status` as it starts, so the last one to
        // run would otherwise leave only half the story on the status bar.
        self.status = format!("Patient Overview: querying {n_studies} study(ies)…");
    }

    /// Dispatch an inline action raised by the combined tab's panel (either
    /// half's Rescan,
    /// Stop/Resume thumbnails, select a series not yet in the tree).
    pub(in crate::app) fn handle_patient_overview_action(
        &mut self,
        tab_idx: usize,
        action: crate::ui::patient_overview::PatientOverviewAction,
        ui: &mut egui::Ui,
    ) {
        use crate::ui::patient_overview::PatientOverviewAction;
        match action {
            PatientOverviewAction::RescanRtBundles => {
                let Some(tab) = self.instance_tabs.get(tab_idx) else {
                    return;
                };
                let TabContent::PatientOverview { viewer, .. } = &tab.content else {
                    return;
                };
                // Rescan is only ever raised while the RT half has a state to
                // rescan — the button lives inside its own `Some` branch.
                let Some(rt_bundles) = viewer.rt_bundles.as_ref() else {
                    return;
                };
                let study_uids = rt_bundles.study_uids.clone();
                self.run_rt_bundles_for_tab(tab_idx, study_uids, true, ui.ctx());
            }
            PatientOverviewAction::RescanSeries => {
                self.handle_series_overview_action(
                    tab_idx,
                    crate::ui::series_overview::SeriesOverviewAction::Rescan,
                    ui,
                );
            }
            PatientOverviewAction::ReloadFromServer => {
                // The scope itself changed (a new study, or a feed that lost
                // entries), so the tree has to be re-queried before the overview
                // can be rebuilt over it — the overview's scope is built from
                // `patient.studies`, which is exactly what is out of date.
                //
                // `start_patient_overview` runs again once the query lands; the
                // flag is cleared here so a second report can raise it anew.
                let Some(tab) = self.instance_tabs.get_mut(tab_idx) else {
                    return;
                };
                let TabContent::PatientOverview {
                    browser_id, stale, ..
                } = &mut tab.content
                else {
                    return;
                };
                *stale = false;
                tab.label = OVERVIEW_LABEL.to_owned();
                let browser_id = *browser_id;
                let Some(bi) = self.browser_idx_by_id(browser_id) else {
                    self.status = "The browser tab this overview came from is closed.".to_owned();
                    return;
                };
                self.browser_tabs[bi].pending_overview_reload = true;
                self.refresh_tab_from_backend(bi);
            }
            PatientOverviewAction::StopSeriesThumbs => {
                self.handle_series_overview_action(
                    tab_idx,
                    crate::ui::series_overview::SeriesOverviewAction::Stop,
                    ui,
                );
            }
            PatientOverviewAction::ResumeSeriesThumbs => {
                self.handle_series_overview_action(
                    tab_idx,
                    crate::ui::series_overview::SeriesOverviewAction::Resume,
                    ui,
                );
            }
            PatientOverviewAction::SelectSeries {
                study_uid,
                series_uid,
            } => {
                self.handle_series_overview_action(
                    tab_idx,
                    crate::ui::series_overview::SeriesOverviewAction::Select {
                        study_uid,
                        series_uid,
                    },
                    ui,
                );
            }
            PatientOverviewAction::OpenRegistration {
                pi,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
            } => {
                self.handle_series_overview_action(
                    tab_idx,
                    crate::ui::series_overview::SeriesOverviewAction::OpenRegistration {
                        pi,
                        study_uid,
                        series_uid,
                        sop_uid,
                        sop_class_uid,
                    },
                    ui,
                );
            }
        }
    }
}
