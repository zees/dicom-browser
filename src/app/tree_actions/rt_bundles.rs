//! Running the RT Bundles half of the combined Patient Overview tab (plan-39):
//! the "Patient Overview" trigger's RT sweep, and the panel's own Rescan.

use std::sync::Arc;

use log::info;

use crate::model::{RtBundlePhase, RtBundleState};
use crate::rt_bundle_cache::RtBundleCache;

use super::super::DicomBrowserApp;
use super::super::rt_bundle_worker::{RtBundleRequest, RtRunHandle, run_rt_bundle_worker};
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
    /// Re-run the RT half over **its stored scope** after the change feed
    /// reported one of its studies (plan-43 §8).
    ///
    /// Two things this deliberately does not do:
    ///
    /// - **It does not pass the changed subset.** `same_scope` compares the
    ///   whole list, so a narrowed scope takes the `else` branch and replaces
    ///   the state — blanking every other study's bundles. The narrowing
    ///   happens inside the worker's own diff instead.
    /// - **It does not set `ignore_cache`.** Phase A re-queries the archive and
    ///   corrects the cache on every run; `ignore_cache` is the user's Rescan
    ///   hammer, which drops the scope's cached rows and re-extracts
    ///   everything. A change report is a reason to look, not to distrust what
    ///   is stored.
    pub(in crate::app) fn refresh_rt_bundles_for_changes(
        &mut self,
        tab_idx: usize,
        ctx: &egui::Context,
    ) {
        let Some(tab) = self.instance_tabs.get(tab_idx) else {
            return;
        };
        let TabContent::PatientOverview { viewer, .. } = &tab.content else {
            return;
        };
        let Some(state) = viewer.rt_bundles.as_ref() else {
            return; // this half has not been run at all
        };
        if matches!(
            state.phase,
            RtBundlePhase::Phase1InProgress | RtBundlePhase::Phase2InProgress
        ) {
            // A sweep is already running and will see the change; starting a
            // second would re-retrieve what the first is already fetching.
            return;
        }
        let scope = state.study_uids.clone();
        if scope.is_empty() {
            return;
        }
        self.run_rt_bundles_for_tab(tab_idx, scope, false, ctx);
    }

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
            rt_run,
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
            state.preview_pass = None;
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
        // Replacing the handle cancels the previous run, whose preview pass
        // may still be fetching doses in the background.
        let (handle, cancel) = RtRunHandle::new();
        *rt_run = Some(handle);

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
            cancel,
        });
        self.status = if ignore_cache {
            "Rescanning RT data…".to_owned()
        } else {
            "Querying RT data…".to_owned()
        };
    }
}
