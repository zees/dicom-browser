//! Starting an RT bundle discovery run ("View RT Data", and its Rescan).

use std::sync::Arc;

use log::info;

use crate::model::{RtBundlePhase, RtBundleState};
use crate::rt_bundle_cache::RtBundleCache;
use crate::sqlite_cache::archive_key;
use crate::ui::structure_view::StructureViewContent;

use super::super::DicomBrowserApp;
use super::super::rt_bundle_worker::{RtBundleRequest, run_rt_bundle_worker};

impl DicomBrowserApp {
    /// "View RT Data" on a Patient or Study node: discover every RTPLAN,
    /// RTSTRUCT and RTDOSE in scope and group them into bundles.
    ///
    /// `ignore_cache` is the Rescan path — it drops this scope's cached rows
    /// first, so every object is read from the archive again.
    pub(in crate::app) fn start_rt_bundles(
        &mut self,
        pi: usize,
        si: Option<usize>,
        ignore_cache: bool,
        ctx: &egui::Context,
    ) {
        let bi = self.active_browser;
        let Some(backend) = self.browser_tabs[bi].backend.as_ref().map(Arc::clone) else {
            self.status = "No active backend".to_owned();
            return;
        };
        let Some(connection) = self.browser_tabs[bi].connection.clone() else {
            self.status = "No active connection".to_owned();
            return;
        };
        let Some(patient) = self.browser_tabs[bi].patients.get(pi) else {
            return;
        };

        // Collect study UIDs for the requested scope.
        let study_uids: Vec<String> = match si {
            Some(si) => patient
                .studies
                .get(si)
                .map(|s| s.study_instance_uid.clone())
                .into_iter()
                .collect(),
            None => patient
                .studies
                .iter()
                .map(|s| s.study_instance_uid.clone())
                .collect(),
        };
        if study_uids.is_empty() {
            self.status = "No studies loaded — expand the patient node first.".to_owned();
            return;
        }

        let scope_label = super::overview_scope_label(patient, si);
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();

        // A fresh run supersedes anything still in flight for this tab.
        self.browser_tabs[bi].rt_bundle_generation += 1;
        let generation = self.browser_tabs[bi].rt_bundle_generation;
        let browser_id = self.browser_tabs[bi].id;

        let tab = &mut self.browser_tabs[bi];
        // Keep the bundles already on screen through a Rescan of the same
        // scope: replacing them with an empty list would blank the panel for
        // the whole sweep. A different scope starts clean.
        let same_scope = tab
            .rt_bundle_state
            .as_ref()
            .is_some_and(|s| s.pi == pi && s.si == si);
        match tab.rt_bundle_state.as_mut() {
            Some(state) if same_scope => {
                state.generation = generation;
                state.phase = RtBundlePhase::Phase1InProgress;
                state.scope_label = scope_label;
                state.patient_name = patient_name;
                state.patient_id = patient_id;
                state.failed_scans.clear();
            }
            _ => {
                // The view options survive a change of scope — see the same
                // carry-over in `start_series_overview`.
                let view = tab
                    .rt_bundle_state
                    .as_ref()
                    .map(|s| s.view.clone())
                    .unwrap_or_default();
                let mut state = RtBundleState::starting(
                    pi,
                    si,
                    patient_name,
                    patient_id,
                    scope_label,
                    generation,
                );
                state.view = view;
                tab.rt_bundle_state = Some(state);
            }
        }
        // The RT Bundles tab appears as soon as the state exists; select it so
        // the query is visible while it runs.
        tab.structure_view_content = StructureViewContent::RtBundles;
        self.show_structure_view = true;

        info!(
            "[rt_bundle_worker] starting over {} study(ies){}",
            study_uids.len(),
            if ignore_cache { " (rescan)" } else { "" }
        );
        run_rt_bundle_worker(RtBundleRequest {
            backend,
            browser_id,
            generation,
            archive_key: archive_key(&connection),
            study_uids,
            cache: RtBundleCache::open_default(),
            ignore_cache,
            tx: self.task_tx.clone(),
            ctx: ctx.clone(),
        });
        self.status = if ignore_cache {
            "Rescanning RT data…".to_owned()
        } else {
            "Querying RT data…".to_owned()
        };
    }
}
