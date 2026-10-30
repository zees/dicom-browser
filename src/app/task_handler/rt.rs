use std::sync::Arc;

use dicom_object::DefaultDicomObject;

use crate::model::{
    DecodedDose, DoseReferenceOverview, ImageVolume, OverlayLayer, RtBundlePhase, RtBundleState,
    RtPlan, Structure3D,
};
use crate::ui::diff_viewer::DicomDiffViewer;
use crate::ui::mpr_viewer::{BaseImageSet, BaseSetState};

use super::super::DicomBrowserApp;
use super::super::tab_ids::tab_mut;
use super::super::types::{
    BaseImageSetMsg, PatientTag, RtBundleUpdate, TabContent, TabGroup, TabId,
};

impl DicomBrowserApp {
    pub(super) fn on_structures3d_ready(
        &mut self,
        tab_id: TabId,
        structures: Vec<Structure3D>,
        label: String,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            if !label.is_empty() {
                tab.label = label;
            }
            viewer.set_structures(structures);
        }
        // Structures are present now — apply and clear any workspace-restored
        // settings (including per-structure visibility/color/DVH).
        self.apply_pending_workspace_mpr(tab_id, true);
    }

    // `overlay` is boxed because that's how `TaskResult::DoseOverlayReady`
    // declares the field (dose_worker.rs constructs it that way); nothing to
    // gain by unboxing just at this call site.
    #[allow(clippy::boxed_local)]
    pub(super) fn on_dose_overlay_ready(
        &mut self,
        tab_id: TabId,
        overlay: Box<OverlayLayer>,
        dose_comment: String,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            if !dose_comment.is_empty() {
                tab.label = dose_comment;
            }
            viewer.push_overlay(*overlay);
        }
        self.status = "Dose overlay ready".to_owned();
    }

    pub(super) fn on_dose_selection_ready(
        &mut self,
        tab_id: TabId,
        overlay: Option<Box<OverlayLayer>>,
        decoded: Vec<(String, DecodedDose)>,
        shown_indices: Vec<usize>,
        label: String,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            for (sop_uid, grid) in decoded {
                viewer.dose_grid_cache.insert(sop_uid, grid);
            }
            // Overlay mode replaces the dose wash in place; primary
            // mode delivered the volume via `MprVolumeReady`.
            if let Some(overlay) = overlay {
                viewer.set_dose_overlay(*overlay);
            }
            if let Some(sel) = viewer.rt_dose_selection.as_mut() {
                for (i, flag) in sel.shown.iter_mut().enumerate() {
                    *flag = shown_indices.contains(&i);
                }
                sel.staged = sel.shown.clone();
                sel.loading = false;
            }
            if !label.is_empty() {
                tab.label = label;
            }
        }
        log::info!("[load-timing] tab {tab_id}: dose selection applied");
        self.status = "Dose selection applied".to_owned();
    }

    pub(super) fn on_rt_tab_label(&mut self, tab_id: TabId, label: String) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && !label.is_empty()
        {
            tab.label = label;
        }
    }

    /// A dose-baseline tab's placement (plan-73): kept for every later dose
    /// re-selection, and the selection learns whether the dose is the primary
    /// volume.
    pub(super) fn on_dose_placement_ready(
        &mut self,
        tab_id: TabId,
        placement: crate::model::DosePlacement,
        as_primary: bool,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.dose_placement = Some(std::sync::Arc::new(placement));
            if let Some(sel) = viewer.rt_dose_selection.as_mut() {
                sel.as_primary = as_primary;
            }
        }
    }

    pub(super) fn on_rt_plan_ready(
        &mut self,
        tab_id: TabId,
        plan: RtPlan,
        image_refs: Vec<crate::model::RtPlanImageRef>,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            tab.label = plan.label.clone();
            viewer.set_rt_plan(plan);
            // The plan's DRRs, against what the bundle's sweep located: the
            // list the MLC pane loads from on request. Nothing for a plan
            // opened outside a bundle (plan-57 §7).
            viewer.resolve_plan_rt_images(&image_refs);
        }
        self.status = "RT plan ready".to_owned();
    }

    pub(super) fn on_rt_plan_for_mlc_tab(&mut self, tab_id: TabId, plan: Option<RtPlan>) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::MlcLeaves {
                viewer, loading, ..
            } = &mut tab.content
        {
            if let Some(plan) = plan {
                tab.label = plan.label.clone();
                tab.detail = (!plan.datetime.is_empty()).then(|| plan.datetime.clone());
                viewer.set_plan(plan);
            }
            *loading = false;
        }
        self.status = "MLC viewer ready".to_owned();
    }

    pub(super) fn on_dose_ref_overview_ready(
        &mut self,
        tab_id: TabId,
        overview: DoseReferenceOverview,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::DoseReference {
                viewer, loading, ..
            } = &mut tab.content
        {
            if !overview.plan_label.is_empty() {
                tab.label = overview.plan_label.clone();
            }
            tab.detail =
                (!overview.plan_datetime.is_empty()).then(|| overview.plan_datetime.clone());
            viewer.overview = Some(overview);
            *loading = false;
        }
        self.status = "Dose references ready".to_owned();
    }

    pub(super) fn on_reg_parsed(
        &mut self,
        tab_id: TabId,
        backend: Arc<dyn crate::backend::DicomBackend>,
        primary_series_uid: String,
        primary_study_uid: String,
        ui: &mut egui::Ui,
    ) {
        if tab_mut(&mut self.instance_tabs, tab_id).is_none() {
            return;
        }
        // Kick off primary series loading through the normal MPR
        // pipeline, on the backend the REG instance came from.
        let tx = self.task_tx.clone();
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            super::super::series_worker::decode_series_frames(
                backend,
                primary_study_uid,
                primary_series_uid,
                tab_id,
                tx,
                ctx,
            );
        });
        self.status = "REG parsed — loading primary series…".to_owned();
    }

    pub(super) fn on_reg_secondary_volume_ready(
        &mut self,
        tab_id: TabId,
        volume: ImageVolume,
        iop: [f32; 6],
        mapping: crate::model::RegMapping,
        wc: f64,
        ww: f64,
    ) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            viewer.apply_reg_overlay(volume, iop, mapping, wc, ww);
        }
        self.status = "Registration overlay ready".to_owned();
    }

    pub(super) fn on_base_image_sets_ready(&mut self, tab_id: TabId, sets: Vec<BaseImageSetMsg>) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Mpr { viewer, .. } = &mut tab.content
        {
            let sets: Vec<BaseImageSet> = sets
                .into_iter()
                .map(|m| {
                    let modality = m.volume.modality.clone().unwrap_or_default();
                    let slices = m.volume.n_slices();
                    BaseImageSet {
                        label: m.label,
                        series_uid: m.series_uid,
                        study_uid: m.study_uid,
                        depth: 0,
                        details: vec![
                            ("Modality".to_owned(), modality),
                            ("Images".to_owned(), slices.to_string()),
                        ],
                        to_ref_inv: m.to_ref_inv,
                        unplaceable: (!m.placeable)
                            .then(|| "No registration to the current structures".to_owned()),
                        on_demand: false,
                        state: BaseSetState::Ready {
                            volume: Arc::new(m.volume),
                            iop: m.iop,
                            wc: m.wc,
                            ww: m.ww,
                        },
                    }
                })
                .collect();
            viewer.set_alt_base_sets(sets);
        }
    }

    pub(super) fn on_reg_viewer_error(&mut self, tab_id: TabId, error: String) {
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) {
            if let TabContent::Mpr {
                viewer, loading, ..
            } = &mut tab.content
            {
                viewer.error = Some(error.clone());
                *loading = false;
            }
            tab.label = "!".to_owned();
        }
        self.status = format!("Registration error: {error}");
    }

    pub(super) fn on_reg_viewer_status(&mut self, tab_id: TabId, message: String) {
        self.status = message;
        let _ = tab_id;
    }

    pub(super) fn on_diff_viewer_ready(
        &mut self,
        tab_id: TabId,
        boxed_result: Box<Result<(String, DefaultDicomObject, String, DefaultDicomObject), String>>,
    ) {
        let result = *boxed_result;
        // Both objects are in hand: a diff opened before its patients were known
        // (a deep link, a restored workspace) can now be filed — under the one
        // patient when the sides agree, under "Misc." when they don't.
        let resolved = match &result {
            Ok((_, lo, _, ro)) => {
                let (left, right) = (PatientTag::from_object(lo), PatientTag::from_object(ro));
                Some(if left.key() == right.key() {
                    TabGroup::of(left)
                } else {
                    TabGroup::Misc
                })
            }
            Err(_) => None,
        };
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && matches!(tab.group, TabGroup::Unresolved)
            && let Some(group) = resolved
        {
            tab.group = group;
        }
        if let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Diff {
                viewer,
                loading,
                error,
                ..
            } = &mut tab.content
        {
            match result {
                Ok((ll, lo, rl, ro)) => match DicomDiffViewer::from_objects(ll, lo, rl, ro) {
                    Ok(diff) => {
                        *viewer = Some(diff);
                        *loading = false;
                        *error = None;
                        tab.label = "DIFF".to_owned();
                        self.status = "DICOM diff loaded".to_owned();
                    }
                    Err(e) => {
                        *viewer = None;
                        *loading = false;
                        *error = Some(e.clone());
                        tab.label = "!".to_owned();
                        self.status = format!("Could not build diff: {e}");
                    }
                },
                Err(e) => {
                    *viewer = None;
                    *loading = false;
                    *error = Some(e.clone());
                    tab.label = "!".to_owned();
                    self.status = format!("Diff load failed: {e}");
                }
            }
        }
    }

    /// Phase 0: bundles rebuilt from the RT bundle cache. Painted immediately,
    /// flagged `from_cache` so the panel can say the live sweep is still
    /// running, and left in `Phase1InProgress` — the run has not been
    /// confirmed by any query yet.
    pub(super) fn on_rt_bundles_cached(&mut self, tab_id: TabId, update: RtBundleUpdate) {
        self.apply_rt_bundle_update(tab_id, update, |state| {
            state.from_cache = true;
            state.phase = RtBundlePhase::Phase1InProgress;
        });
    }

    /// Objects retrieved so far. The live query has run, so the bundles are
    /// no longer the cache's; the phase follows the stage being retrieved.
    pub(super) fn on_rt_bundles_progress(&mut self, tab_id: TabId, update: RtBundleUpdate) {
        let phase = update
            .progress
            .map_or(RtBundlePhase::Phase1InProgress, |p| p.stage.phase());
        self.apply_rt_bundle_update(tab_id, update, |state| {
            state.from_cache = false;
            state.phase = phase;
        });
    }

    pub(super) fn on_rt_bundles_phase2(&mut self, tab_id: TabId, update: RtBundleUpdate) {
        let count = update.bundles.len();
        let applied = self.apply_rt_bundle_update(tab_id, update, |state| {
            state.from_cache = false;
            state.phase = RtBundlePhase::Complete;
        });
        if applied {
            self.status = format!("RT data loaded: {count} bundle(s)");
        }
    }

    /// Bytes arriving within the stage on screen. A tick from a superseded
    /// run, or one that lands after its stage has moved on, is dropped.
    pub(super) fn on_rt_bundles_transfer(
        &mut self,
        tab_id: TabId,
        generation: u64,
        transfer: crate::model::RtTransferProgress,
    ) {
        let Some(state) = self.rt_bundle_state_for(tab_id) else {
            return; // tab closed
        };
        if state.generation != generation || state.progress.map(|p| p.stage) != Some(transfer.stage)
        {
            return;
        }
        state.transfer = Some(transfer);
    }

    /// Progress of the background pass, and the previews and details it
    /// collected since the last message.
    pub(super) fn on_rt_bundle_preview_pass(
        &mut self,
        tab_id: TabId,
        generation: u64,
        pass: Option<crate::model::RtPreviewPass>,
        previews: Vec<(String, std::sync::Arc<crate::model::ThumbImage>)>,
        details: Vec<(String, std::sync::Arc<crate::model::RtObjectDetail>)>,
    ) {
        let Some(state) = self.rt_bundle_state_for(tab_id) else {
            return; // tab closed
        };
        if state.generation != generation {
            return; // a superseded run
        }
        state.previews.extend(previews);
        state.details.extend(details);
        state.preview_pass = pass;
    }

    pub(super) fn on_rt_bundles_error(&mut self, tab_id: TabId, generation: u64, message: String) {
        let Some(state) = self.rt_bundle_state_for(tab_id) else {
            return; // tab closed
        };
        if state.generation != generation {
            return; // a superseded run
        }
        // Bundles painted from the cache stay on screen behind the banner:
        // stale data plus a warning beats an empty panel.
        state.phase = RtBundlePhase::Error(message.clone());
        self.status = format!("RT data error: {message}");
    }

    /// The RT Bundles half of a `PatientOverview` tab, if `tab_id` still
    /// names one and it has a run in progress.
    fn rt_bundle_state_for(&mut self, tab_id: TabId) -> Option<&mut RtBundleState> {
        let tab = tab_mut(&mut self.instance_tabs, tab_id)?;
        let TabContent::PatientOverview { viewer, .. } = &mut tab.content else {
            return None;
        };
        viewer.rt_bundles.as_mut()
    }

    /// Land one phase's bundles on the tab that asked for them.
    ///
    /// Returns whether the update was applied: a reply whose generation does
    /// not match the tab's current run is dropped. With Phase 0 painting
    /// instantly, a slow Phase 2 from a superseded run would otherwise
    /// overwrite the fresh list (plan-37).
    fn apply_rt_bundle_update(
        &mut self,
        tab_id: TabId,
        update: RtBundleUpdate,
        set_phase: impl FnOnce(&mut RtBundleState),
    ) -> bool {
        let Some(state) = self.rt_bundle_state_for(tab_id) else {
            return false; // tab closed
        };
        if state.generation != update.generation {
            return false;
        }
        state.bundles = update.bundles;
        state.failed_scans = update.failed;
        // Merged, not replaced: a preview that arrived with an earlier phase
        // must survive a later update that did not re-send it.
        state.previews.extend(update.previews);
        state.details.extend(update.details);
        state.progress = update.progress;
        state.image_locations = update.image_locations;
        // Byte counts belong to one stage; a new stage starts from nothing.
        if state.transfer.map(|t| t.stage) != state.progress.map(|p| p.stage) {
            state.transfer = None;
        }
        set_phase(state);
        // A bundle tab restored before the scan finds its bundle only now.
        self.refresh_bundle_image_sets_for_overview(tab_id);
        true
    }
}
