//! Running the RT Bundles half of the combined Patient Overview tab (plan-39):
//! the "Patient Overview" trigger's RT sweep, and the panel's own Rescan.

use std::sync::Arc;

use log::info;

use crate::model::{RtBundlePhase, RtBundleState, RtDoseInfo};
use crate::rt_bundle_cache::RtBundleCache;
use crate::ui::mpr_viewer::LoadedInstanceRef;

use super::super::DicomBrowserApp;
use super::super::dose_worker::{FirstImageGate, load_dose_selection};
use super::super::rt_bundle_worker::{RtBundleRequest, RtRunHandle, run_rt_bundle_worker};
use super::super::types::{TabContent, TabId};

impl DicomBrowserApp {
    /// Run (or Rescan) the RT Bundles half of `tab_id`'s combined tab over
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
        tab_id: TabId,
        ctx: &egui::Context,
    ) {
        let Some(tab) = self.tab_by_id(tab_id) else {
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
        self.run_rt_bundles_for_tab(tab_id, scope, false, ctx);
    }

    pub(in crate::app) fn run_rt_bundles_for_tab(
        &mut self,
        tab_id: TabId,
        study_uids: Vec<String>,
        ignore_cache: bool,
        ctx: &egui::Context,
    ) {
        let Some(tab) = self.tab_by_id_mut(tab_id) else {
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
            tab_id,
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

impl DicomBrowserApp {
    pub(super) fn view_rt_structure_set_from_bundle(
        &mut self,
        pi: usize,
        rtstruct: crate::backend::InstanceRef,
        ui: &mut egui::Ui,
    ) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let inst = LoadedInstanceRef::of_modality("RTSTRUCT", rtstruct.clone());
        let ss_sop = rtstruct.sop_uid.clone();
        let tab_id = self.open_rtstruct_viewer(ui, pi, rtstruct);
        self.set_loaded_instances(tab_id, vec![inst]);
        self.set_rt_bundle_display_info(tab_id, None, None, Some(&ss_sop));
    }

    pub(super) fn view_rt_plan(
        &mut self,
        pi: usize,
        plan: crate::backend::InstanceRef,
        rtstruct: Option<crate::backend::InstanceRef>,
        rt_image_locations: Arc<crate::model::RtImageLocations>,
        ui: &mut egui::Ui,
    ) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let Some(rtstruct) = rtstruct else {
            self.status =
                "RT Plan view requires a linked RT Structure Set with image data.".to_owned();
            return;
        };

        let instances = vec![
            LoadedInstanceRef::of_modality("RTSTRUCT", rtstruct.clone()),
            LoadedInstanceRef::of_modality("RTPLAN", plan.clone()),
        ];
        let plan_sop = plan.sop_uid.clone();
        let tab_id = self.open_rtstruct_viewer(ui, pi, rtstruct);
        self.spawn_rtplan_load(ui, plan, tab_id);
        self.set_loaded_instances(tab_id, instances);
        self.set_rt_bundle_display_info(tab_id, Some(&plan_sop), None, None);
        self.set_rt_image_locations(tab_id, rt_image_locations);
    }

    pub(super) fn view_rt_dose(
        &mut self,
        request: crate::ui::tree_view::RtDoseView,
        ui: &mut egui::Ui,
    ) {
        let crate::ui::tree_view::RtDoseView {
            pi,
            dose,
            initial_dose_sop_uids,
            plan,
            rtstruct,
            rt_image_locations,
        } = request;
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }

        // Resolve the owning bundle's full dose list — it feeds the
        // dose selection UI and the initial load. When the bundle
        // is not found (should not happen — the action originates
        // from the bundle panel), fall back to the anchor dose.
        let bundle_doses: Vec<RtDoseInfo> = self
            .rt_bundle_state_for_patient(pi)
            .and_then(|st| {
                st.bundles
                    .iter()
                    .find(|b| b.doses.iter().any(|d| d.sop_uid == dose.sop_uid))
            })
            .map(|b| b.doses.clone())
            .unwrap_or_else(|| {
                vec![RtDoseInfo {
                    sop_uid: dose.sop_uid.clone(),
                    study_uid: dose.study_uid.clone(),
                    series_uid: dose.series_uid.clone(),
                    sop_class_uid: dose.sop_class_uid.clone(),
                    dose_comment: String::new(),
                    dose_type: String::new(),
                    dose_summation_type: String::new(),
                    referenced_plan_uid: None,
                    referenced_rtstruct_uid: None,
                    referenced_beam_number: None,
                    frame_of_reference_uid: String::new(),
                    extent_mm: None,
                    grid: None,
                    dose_units: String::new(),
                    encoding: crate::model::DoseEncoding::RtDose,
                    content_label: String::new(),
                }]
            });
        // Indices + infos of the doses to load initially. Empty =
        // ambiguous topology; nothing loads and the dialog opens.
        let initial_selection: Vec<(usize, RtDoseInfo)> = bundle_doses
            .iter()
            .enumerate()
            .filter(|(_, d)| {
                initial_dose_sop_uids.contains(&d.sop_uid)
                    || (initial_dose_sop_uids.is_empty()
                        && bundle_doses.len() == 1
                        && d.sop_uid == dose.sop_uid)
            })
            .map(|(i, d)| (i, d.clone()))
            .collect();

        let has_rtstruct = rtstruct.is_some();

        // Loaded-instances sidebar list (anchor dose + optional
        // RTSTRUCT / RTPLAN), built before the refs are moved.
        let mut instances = Vec::new();
        if let Some(ss) = &rtstruct {
            instances.push(LoadedInstanceRef::of_modality("RTSTRUCT", ss.clone()));
        }
        instances.push(LoadedInstanceRef::of_modality("RTDOSE", dose.clone()));
        if let Some(p) = &plan {
            instances.push(LoadedInstanceRef::of_modality("RTPLAN", p.clone()));
        }

        // Capture UIDs for bundle lookup before moves.
        let dose_sop_for_lookup = dose.sop_uid.clone();
        let plan_sop_for_lookup = plan.as_ref().map(|p| p.sop_uid.clone());
        let as_primary = !has_rtstruct;

        let tab_id = match rtstruct {
            // open_rtstruct_viewer spawns thread 1: RTSTRUCT + CT.
            Some(ss) => self.open_rtstruct_viewer(ui, pi, ss),
            // Dose-only bundle: the dose becomes the primary volume.
            None => self.open_dose_viewer(pi, dose.sop_uid.clone(), !initial_selection.is_empty()),
        };

        // Thread 2: the initial dose set — in parallel with the
        // RTSTRUCT/CT thread. Nothing to spawn when the topology is
        // ambiguous; the selection dialog opens instead.
        if !initial_selection.is_empty() {
            let tx = self.task_tx.clone();
            let ctx = ui.ctx().clone();
            let backend = Arc::clone(
                self.browser_tabs[self.active_browser]
                    .backend
                    .as_ref()
                    .unwrap(),
            );
            let selection = initial_selection;
            // With a structure set its CT loads alongside: hold the
            // dose's pixel conversion until the first image is up.
            let gate = match self.tab_by_id_mut(tab_id).map(|t| &mut t.content) {
                Some(TabContent::Mpr { viewer, .. }) if has_rtstruct && viewer.volume.is_none() => {
                    let (gate, signal) = FirstImageGate::closed();
                    viewer.first_image_signal = Some(signal);
                    gate
                }
                _ => FirstImageGate::open(),
            };
            std::thread::spawn(move || {
                load_dose_selection(
                    backend,
                    selection,
                    std::collections::HashMap::new(),
                    as_primary,
                    None,
                    gate,
                    tab_id,
                    tx,
                    ctx,
                );
            });
        }

        if let Some(plan) = plan {
            self.spawn_rtplan_load(ui, plan, tab_id);
        }
        self.set_loaded_instances(tab_id, instances);
        self.set_rt_bundle_display_info(
            tab_id,
            plan_sop_for_lookup.as_deref(),
            Some(&dose_sop_for_lookup),
            None,
        );
        self.set_rt_image_locations(tab_id, rt_image_locations);
        // Install the dose list for the selection UI (no-op when
        // the bundle has fewer than two doses).
        if let Some(tab) = self.tab_by_id_mut(tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.init_dose_selection(bundle_doses, &initial_dose_sop_uids, as_primary);
        }
    }

    pub(super) fn view_baseline_bundle(
        &mut self,
        pi: usize,
        kos: crate::backend::InstanceRef,
        primary_dose_sop_uid: String,
        initial_dose_sop_uid: String,
        ui: &mut egui::Ui,
    ) {
        if self.browser_tabs[self.active_browser].backend.is_none() {
            self.status = "No active backend".to_owned();
            return;
        }
        let Some(bundle) = self.rt_bundle_state_for_patient(pi).and_then(|st| {
            st.bundles
                .iter()
                .find(|b| b.key() == Some(primary_dose_sop_uid.as_str()))
                .cloned()
        }) else {
            self.status = "The baseline is no longer listed — rescan the RT bundles.".to_owned();
            return;
        };
        let Some(baseline) = bundle.baseline.as_deref() else {
            return;
        };
        let doses = bundle.doses.clone();
        let initial = doses
            .iter()
            .position(|d| d.sop_uid == initial_dose_sop_uid)
            .unwrap_or(0);
        let initial_sop = doses[initial].sop_uid.clone();

        // Loaded-instances sidebar: the KOS, the doses' maps, the SEGs.
        let mut instances = vec![LoadedInstanceRef::of_modality("KO", kos.clone())];
        instances.extend(doses.iter().map(|d| {
            let label = if d.content_label.is_empty() {
                "Dose"
            } else {
                d.content_label.as_str()
            };
            LoadedInstanceRef::new(label, "RT", d.into())
        }));
        instances.extend(
            baseline
                .segs
                .iter()
                .map(|r| LoadedInstanceRef::of_modality("SEG", r.into())),
        );

        let (tab_id, opened) =
            self.open_baseline_viewer(ui, pi, &bundle.label, kos, doses.clone(), initial);
        if !opened {
            return;
        }
        self.set_loaded_instances(tab_id, instances);
        self.set_rt_bundle_display_info(tab_id, None, Some(&primary_dose_sop_uid), None);
        // The worker says whether the dose ends up the primary
        // volume (`DosePlacementReady`); an overlay until then.
        if let Some(tab) = self.tab_by_id_mut(tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.init_dose_selection(doses, &[initial_sop], false);
        }
    }
}
