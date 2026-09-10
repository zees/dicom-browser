//! Running the RT Bundles half of the combined Patient Overview tab (plan-39):
//! the "Patient Overview" trigger's RT sweep, and the panel's own Rescan.

use std::sync::Arc;

use log::info;

use crate::model::{RtBundlePhase, RtBundleState};
use crate::rt_bundle_cache::RtBundleCache;

use super::super::DicomBrowserApp;
use super::super::rt_bundle_worker::{RtBundleRequest, run_rt_bundle_worker};
use super::super::types::TabContent;

impl DicomBrowserApp {
    /// Run (or Rescan) the RT Bundles half of `tab_idx`'s combined tab over
    /// `study_uids`: discover every RTPLAN, RTSTRUCT and RTDOSE in scope and
    /// group them into bundles.
    ///
    /// Used both by `start_patient_overview` (a fresh trigger from the tree,
    /// scope freshly resolved) and the panel's own Rescan button (the tab's
    /// already-stored scope, replayed with `ignore_cache: true`) — the panel
    /// needs no tree access to rescan itself.
    ///
    /// `ignore_cache` is the Rescan path — it drops this scope's cached rows
    /// first, so every object is read from the archive again.
    pub(in crate::app) fn run_rt_bundles_for_tab(
        &mut self,
        tab_idx: usize,
        study_uids: Vec<String>,
        ignore_cache: bool,
        ctx: &egui::Context,
    ) {
        let Some(tab) = self.instance_tabs.get_mut(tab_idx) else {
            return;
        };
        let TabContent::PatientOverview {
            viewer,
            backend,
            archive_key,
            ..
        } = &mut tab.content
        else {
            return;
        };

        // Keep the bundles already on screen through a Rescan of the same
        // scope: replacing them with an empty list would blank the panel for
        // the whole sweep. A different scope (or no run yet) starts clean.
        let same_scope = viewer
            .rt_bundles
            .as_ref()
            .is_some_and(|s| s.study_uids == study_uids);
        let generation = viewer.rt_bundles.as_ref().map_or(0, |s| s.generation) + 1;
        if same_scope {
            let state = viewer.rt_bundles.as_mut().expect("same_scope implies Some");
            state.generation = generation;
            state.phase = RtBundlePhase::Phase1InProgress;
            state.failed_scans.clear();
        } else {
            let view = viewer
                .rt_bundles
                .as_ref()
                .map(|s| s.view.clone())
                .unwrap_or_default();
            let mut state = RtBundleState::starting(study_uids.clone(), generation);
            state.view = view;
            viewer.rt_bundles = Some(state);
        }

        let backend = Arc::clone(backend);
        let archive_key = archive_key.clone();

        info!(
            "[rt_bundle_worker] starting over {} study(ies){}",
            study_uids.len(),
            if ignore_cache { " (rescan)" } else { "" }
        );
        run_rt_bundle_worker(RtBundleRequest {
            backend,
            tab_idx,
            generation,
            archive_key,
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
