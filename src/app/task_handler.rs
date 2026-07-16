use std::sync::Arc;

use crate::backend::references::RefsLoadState;
use crate::model::RtBundlePhase;
use crate::ui::diff_viewer::DicomDiffViewer;
use crate::ui::mpr_viewer::{BaseImageSet, LoadedInstanceRef};

use super::DicomBrowserApp;
use super::series_worker::decode_series_frames;
use super::types::{BrowseHint, TabContent, TaskResult};

fn patient_sort_key(value: &str) -> String {
    value.trim().to_lowercase()
}

impl DicomBrowserApp {
    /// Drain the background task channel, release buffered frames, and finalize
    /// completed series/MPR tabs.  Call once per frame at the start of `ui()`.
    pub(super) fn process_background_results(&mut self, ui: &mut egui::Ui) {
        // ── Top-level query time-out watchdog ─────────────────────────────────
        // Cancel a top-level query that has run past its deadline and show the
        // "search for a specific patient" hint. The backend also self-aborts at
        // roughly the same instant; bumping the generation discards its result.
        if self.loading_patients
            && let Some(deadline) = self.query_deadline
            && std::time::Instant::now() >= deadline
        {
            if let Some(cancel) = self.query_cancel.take() {
                cancel.cancel();
            }
            self.loading_patients = false;
            self.patients_load_progress = None;
            self.query_deadline = None;
            self.query_generation += 1;
            self.browse_hint = BrowseHint::TimedOut(self.query_timeout_secs);
            self.status = format!(
                "Query timed out after {}s — search for a specific patient name or ID",
                self.query_timeout_secs
            );
        }
        // While a query or availability probe is in flight, keep frames coming so
        // the deadline is checked and results are drained even when the tree
        // spinner is not on screen (e.g. the browser panel is hidden).
        if self.loading_patients {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }

        // ── Drain task results ────────────────────────────────────────────────
        const MAX_TASK_RESULTS_PER_FRAME: usize = 32;
        let mut processed = 0usize;
        for _ in 0..MAX_TASK_RESULTS_PER_FRAME {
            let result = match self.task_rx.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Empty)
                | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            };
            processed += 1;
            match result {
                TaskResult::ExternalOpenPaths { paths, focus } => {
                    self.process_local_paths(paths);
                    if focus {
                        self.request_foreground(ui.ctx());
                    }
                }
                TaskResult::PatientsLoadProgress {
                    processed,
                    total,
                    parsed,
                } => {
                    if !self.loading_patients {
                        continue; // late progress from a cancelled/timed-out scan
                    }
                    self.patients_load_progress = Some((processed, total, parsed));
                    if total > 0 {
                        self.status = format!(
                            "Scanning filesystem... {processed}/{total} files (parsed {parsed})"
                        );
                    }
                }
                TaskResult::PatientsLoaded { query_gen, result } => {
                    if query_gen != self.query_generation {
                        // Superseded or already timed out — discard.
                        continue;
                    }
                    self.loading_patients = false;
                    self.patients_load_progress = None;
                    self.query_deadline = None;
                    self.query_cancel = None;
                    self.browse_hint = BrowseHint::None;
                    match result {
                        Ok(mut patients) => {
                            patients.sort_by(|left, right| {
                                patient_sort_key(&left.patient_name)
                                    .cmp(&patient_sort_key(&right.patient_name))
                                    .then_with(|| {
                                        patient_sort_key(&left.patient_id)
                                            .cmp(&patient_sort_key(&right.patient_id))
                                    })
                            });
                            self.patients = patients;
                            self.tree_state =
                                crate::ui::tree_view::TreeViewState::from_patients(&self.patients);
                            self.selection = crate::ui::tree_view::TreeSelection::default();
                            self.status = format!(
                                "Connected: {}  ({} patients)",
                                self.address_bar.current,
                                self.patients.len()
                            );
                            self.try_progress_pending_navigation(ui.ctx());
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            if !self.try_open_tls_prompt_for_current_error(&msg) {
                                self.status = format!("Error: {e}");
                            }
                            self.pending_navigation = None;
                        }
                    }
                }
                TaskResult::AvailabilityChecked { query_gen, result } => {
                    if query_gen != self.query_generation {
                        continue; // superseded by a newer connect/query
                    }
                    self.loading_patients = false;
                    self.patients_load_progress = None;
                    match result {
                        Ok(msg) => {
                            self.browse_hint = BrowseHint::Available(msg);
                            self.status =
                                format!("Connected (not queried): {}", self.address_bar.current);
                        }
                        Err(e) => {
                            self.browse_hint = BrowseHint::None;
                            if !self.try_open_tls_prompt_for_current_error(&e) {
                                self.status = format!("Connection check failed: {e}");
                            }
                        }
                    }
                }
                TaskResult::SeriesStreamItem { pi, si, series } => {
                    self.patients[pi].studies[si].series.push(series);
                    self.tree_state.series_open[pi][si].push(false);
                    let loaded = self.patients[pi].studies[si].series.len();
                    self.status = format!("Loading series... ({loaded})");
                }
                TaskResult::SeriesStreamDone { pi, si, result } => {
                    match result {
                        Ok(()) => {
                            let n = self.patients[pi].studies[si].series.len();
                            self.patients[pi].studies[si].load_state =
                                crate::backend::LoadState::Loaded;
                            self.status = format!("Loaded {n} series");
                            self.try_progress_pending_navigation(ui.ctx());
                        }
                        Err(e) => {
                            self.patients[pi].studies[si].load_state =
                                crate::backend::LoadState::Error(e.to_string());
                            let msg = e.to_string();
                            if !self.try_open_tls_prompt_for_current_error(&msg) {
                                self.status = format!("Error loading series: {e}");
                            }
                            self.pending_navigation = None;
                        }
                    }
                    // A running search may have requested this series list
                    // (study was unexpanded when the search started); let it
                    // continue with the study's instance queries.
                    self.on_search_series_loaded(pi, si, ui.ctx());
                }
                TaskResult::InstancesLoaded {
                    pi,
                    si,
                    ri,
                    search_gen,
                    result,
                } => {
                    match result {
                        Ok(mut instances) => {
                            let n = instances.len();
                            let series = &mut self.patients[pi].studies[si].series[ri];
                            crate::backend::sort_instances(&mut instances, &series.modality);
                            series.instances = instances;
                            series.load_state = crate::backend::LoadState::Loaded;
                            if search_gen.is_none() {
                                self.status = format!("Loaded {n} instances");
                                self.try_progress_pending_navigation(ui.ctx());
                            }
                            if let Some(generation) = search_gen
                                && generation == self.search.generation
                                && self.search.running
                            {
                                self.search.pending = self.search.pending.saturating_sub(1);
                                if self.search.pending == 0 && self.search.pending_series == 0 {
                                    self.search.running = false;
                                    self.finalize_search();
                                    if let Some(queued_text) = self.search.queued.take() {
                                        self.search.text = queued_text;
                                        self.start_search_queries(ui.ctx());
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if let Some(generation) = search_gen {
                                // C-FIND error during search — decrement pending and continue
                                if generation == self.search.generation && self.search.running {
                                    self.search.pending = self.search.pending.saturating_sub(1);
                                    if self.search.pending == 0 && self.search.pending_series == 0
                                    {
                                        self.search.running = false;
                                        self.finalize_search();
                                        if let Some(queued_text) = self.search.queued.take() {
                                            self.search.text = queued_text;
                                            self.start_search_queries(ui.ctx());
                                        }
                                    }
                                }
                            } else {
                                self.patients[pi].studies[si].series[ri].load_state =
                                    crate::backend::LoadState::Error(e.to_string());
                                let msg = e.to_string();
                                if !self.try_open_tls_prompt_for_current_error(&msg) {
                                    self.status = format!("Error loading instances: {e}");
                                }
                                self.pending_navigation = None;
                            }
                        }
                    }
                }
                TaskResult::InstanceFileReady {
                    tab_idx,
                    series_desc,
                    inst_num,
                    result,
                } => match result {
                    Ok(obj) => {
                        if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                            match &mut tab.content {
                                TabContent::Attribute {
                                    viewer, loading, ..
                                } => {
                                    viewer.view_object(obj);
                                    *loading = false;
                                }
                                TabContent::StructuredReport {
                                    viewer, loading, ..
                                } => {
                                    viewer.parse_object(&obj);
                                    *loading = false;
                                }
                                _ => {}
                            }
                        }
                        self.status = format!(
                            "Opened full instance: {} | Instance #{}",
                            series_desc, inst_num
                        );
                    }
                    Err(e) => {
                        if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                            match &mut tab.content {
                                TabContent::Attribute { loading, .. }
                                | TabContent::StructuredReport { loading, .. } => {
                                    *loading = false;
                                }
                                _ => {}
                            }
                            tab.label = "!".to_owned();
                        }
                        self.status = format!("Could not retrieve instance object: {e}");
                    }
                },
                TaskResult::SeriesViewerWl { tab_idx, wc, ww } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.window_center = wc;
                        viewer.window_width = ww;
                    }
                }
                TaskResult::SeriesViewerTotal { tab_idx, total } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { total_frames, .. } = &mut tab.content
                    {
                        *total_frames = total;
                    }
                }
                TaskResult::SeriesViewerRetrieveProgress {
                    tab_idx,
                    retrieved,
                    total,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr {
                            retrieved_instances,
                            total_instances,
                            ..
                        } = &mut tab.content
                    {
                        *retrieved_instances = retrieved;
                        *total_instances = total;
                    }
                }
                TaskResult::SeriesViewerFrame {
                    tab_idx,
                    instance_order,
                    frame_in_instance,
                    frame,
                    sop_uid,
                } => {
                    // Buffer — released in batches below so the progress bar
                    // advances across multiple repaints.
                    self.frame_inbox.push_back((
                        tab_idx,
                        instance_order,
                        frame_in_instance,
                        frame,
                        sop_uid,
                    ));
                }
                TaskResult::SeriesViewerError { tab_idx, error } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
                        if let TabContent::Mpr {
                            viewer, loading, ..
                        } = &mut tab.content
                        {
                            viewer.error = Some(error.clone());
                            *loading = false;
                        }
                        tab.label = "!".to_owned();
                    }
                    self.status = format!("Series viewer error: {error}");
                }
                TaskResult::SeriesViewerDone { tab_idx } => {
                    // Mark as done; finalized below once frame_inbox is empty
                    // for this tab so we don't clear loading prematurely.
                    self.pending_done.insert(tab_idx);
                }
                TaskResult::SeriesViewerSpacing {
                    tab_idx,
                    spacing_mm,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.pending.spacing_mm = Some(spacing_mm);
                    }
                }
                TaskResult::SeriesViewerIop { tab_idx, iop } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.pending.iop = Some(iop);
                    }
                }
                TaskResult::SeriesViewerModality { tab_idx, modality } => {
                    // Stage the modality so the streaming-build thread can
                    // attach it to the finished ImageVolume. The viewer reads
                    // modality back out of the volume in apply_volume.
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.pending.modality = Some(modality);
                    }
                }
                TaskResult::SeriesViewerNativeRef {
                    tab_idx,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                    modality,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                        && viewer.native_instance_ref.is_none()
                    {
                        viewer.native_instance_ref = Some(LoadedInstanceRef {
                            label: modality.clone(),
                            modality,
                            study_uid,
                            series_uid,
                            sop_uid,
                            sop_class_uid,
                        });
                    }
                }
                TaskResult::MprBuildProgress {
                    tab_idx,
                    done,
                    total,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.build_progress = Some((done, total));
                    }
                }
                TaskResult::MprVolumeReady { tab_idx, volume } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr {
                            viewer, loading, ..
                        } = &mut tab.content
                    {
                        viewer.apply_volume(volume);
                        *loading = false;
                        self.status = "MPR volume ready".to_owned();
                    }
                }
                TaskResult::MprSliceSopUids { tab_idx, sop_uids } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.slice_sop_uids = sop_uids;
                    }
                }
                TaskResult::Structures3DReady {
                    tab_idx,
                    structures,
                    label,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        if !label.is_empty() {
                            tab.label = label;
                        }
                        viewer.set_structures(structures);
                    }
                }
                TaskResult::DoseOverlayReady {
                    tab_idx,
                    overlay,
                    dose_comment,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        if !dose_comment.is_empty() {
                            tab.label = dose_comment;
                        }
                        viewer.push_overlay(*overlay);
                    }
                    self.status = "Dose overlay ready".to_owned();
                }
                TaskResult::DoseSelectionReady {
                    tab_idx,
                    overlay,
                    decoded,
                    shown_indices,
                    label,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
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
                    self.status = "Dose selection applied".to_owned();
                }
                TaskResult::RtTabLabel { tab_idx, label } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && !label.is_empty()
                    {
                        tab.label = label;
                    }
                }
                TaskResult::RtPlanReady { tab_idx, plan } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        tab.label = plan.label.clone();
                        viewer.set_rt_plan(plan);
                    }
                    self.status = "RT plan ready".to_owned();
                }
                TaskResult::RtPlanForMlcDialog { plan } => {
                    self.mlc_viewer_dialog = Some(crate::ui::mlc_view::MlcViewerDialog::new(plan));
                    self.status = "MLC viewer ready".to_owned();
                }
                TaskResult::DoseRefOverviewReady { tab_idx, overview } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::DoseReference {
                            viewer, loading, ..
                        } = &mut tab.content
                    {
                        if !overview.plan_label.is_empty() {
                            tab.label = overview.plan_label.clone();
                        }
                        viewer.overview = Some(overview);
                        *loading = false;
                    }
                    self.status = "Dose references ready".to_owned();
                }
                TaskResult::FhirResourceReady { tab_idx, result } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::FhirResource {
                            viewer, loading, ..
                        } = &mut tab.content
                    {
                        match result {
                            Ok(resource) => {
                                viewer.set_resource(resource);
                                if let Some(label) = viewer.tab_label() {
                                    tab.label = label;
                                }
                                self.status = "ImagingStudy loaded".to_owned();
                            }
                            Err(e) => {
                                viewer.set_error(e.clone());
                                self.status = format!("ImagingStudy load failed: {e}");
                            }
                        }
                        *loading = false;
                    }
                }
                TaskResult::ReferencesLoaded { sop_uid, result } => {
                    let entry = self.instance_refs.entry(sop_uid).or_default();
                    match result {
                        Ok((from, to)) => {
                            entry.from = from;
                            entry.to = to;
                            entry.load_state = RefsLoadState::Loaded;
                        }
                        Err(e) => {
                            entry.load_state = RefsLoadState::Error(e.0);
                        }
                    }
                }
                TaskResult::RegParsed {
                    tab_idx,
                    primary_series_uid,
                    primary_study_uid,
                    reg_matrix,
                    reg_matrix_inv,
                } => {
                    // Store the matrix in the MPR viewer so it's available when the
                    // secondary volume arrives later.
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.reg_matrix_fwd = Some(reg_matrix);
                        viewer.reg_matrix_inv = Some(reg_matrix_inv);
                    }
                    // Kick off primary series loading through the normal MPR pipeline.
                    if let Some(backend) = self.backend.as_ref().map(Arc::clone) {
                        let tx = self.task_tx.clone();
                        let ctx = ui.ctx().clone();
                        std::thread::spawn(move || {
                            decode_series_frames(
                                backend,
                                primary_study_uid,
                                primary_series_uid,
                                tab_idx,
                                tx,
                                ctx,
                            );
                        });
                    }
                    self.status = "REG parsed — loading primary series…".to_owned();
                }
                TaskResult::RegSecondaryVolumeReady {
                    tab_idx,
                    volume,
                    iop,
                    reg_matrix,
                    reg_matrix_inv,
                    wc,
                    ww,
                } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        viewer.apply_reg_overlay(volume, iop, reg_matrix, reg_matrix_inv, wc, ww);
                    }
                    self.status = "Registration overlay ready".to_owned();
                }
                TaskResult::BaseImageSetsReady { tab_idx, sets } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Mpr { viewer, .. } = &mut tab.content
                    {
                        let sets: Vec<BaseImageSet> = sets
                            .into_iter()
                            .map(|m| BaseImageSet {
                                label: m.label,
                                volume: Arc::new(m.volume),
                                iop: m.iop,
                                to_ref_inv: m.to_ref_inv,
                                wc: m.wc,
                                ww: m.ww,
                                placeable: m.placeable,
                            })
                            .collect();
                        viewer.set_alt_base_sets(sets);
                    }
                }
                TaskResult::RegViewerError { tab_idx, error } => {
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx) {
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
                TaskResult::RegViewerStatus { tab_idx, message } => {
                    self.status = message;
                    let _ = tab_idx;
                }
                TaskResult::DiffViewerReady {
                    tab_idx,
                    result: boxed_result,
                } => {
                    let result = *boxed_result;
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Diff {
                            viewer,
                            loading,
                            error,
                            ..
                        } = &mut tab.content
                    {
                        match result {
                            Ok((ll, lo, rl, ro)) => {
                                match DicomDiffViewer::from_objects(ll, lo, rl, ro) {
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
                                }
                            }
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
                TaskResult::RtBundlesPhase1 { bundles } => {
                    if let Some(state) = self.rt_bundle_state.as_mut() {
                        state.bundles = bundles;
                        state.phase = RtBundlePhase::Phase2InProgress;
                    }
                }
                TaskResult::RtBundlesPhase2 { bundles } => {
                    if let Some(state) = self.rt_bundle_state.as_mut() {
                        let count = bundles.len();
                        state.bundles = bundles;
                        state.phase = RtBundlePhase::Complete;
                        self.status = format!("RT data loaded: {count} bundle(s)");
                    }
                }
                TaskResult::RtBundlesError { message } => {
                    if let Some(state) = self.rt_bundle_state.as_mut() {
                        state.phase = RtBundlePhase::Error(message.clone());
                    }
                    self.status = format!("RT data error: {message}");
                }
                TaskResult::ZipExtracted {
                    temp_guard,
                    zip_name,
                } => {
                    let dir_path = temp_guard.path.to_string_lossy().into_owned();
                    self.address_bar.current = dir_path.clone();
                    self.address_bar.editing = dir_path;
                    self.address_bar.search.clear();
                    self.status = format!("Extracted: {} — scanning…", zip_name);
                    // connect_to_address() drops any previous zip guard; set the
                    // new one afterwards so it outlives the background scan.
                    self.connect_to_address();
                    self.backend_zip_guard = Some(temp_guard);
                }
                TaskResult::ZipExtractFailed { error } => {
                    self.status = format!("ZIP extraction failed: {error}");
                }
                TaskResult::DeleteSetReady { tab_idx, targets } => {
                    let count = targets.len();
                    if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                        && let TabContent::Delete { viewer } = &mut tab.content
                    {
                        viewer.set_targets(targets);
                    }
                    self.status = format!("Delete: {count} instance(s) to review.");
                }
                TaskResult::DeleteDone { deleted, failed } => {
                    self.status = if failed == 0 {
                        format!("Deleted {deleted} instance(s).")
                    } else {
                        format!("Deleted {deleted} instance(s); {failed} failed.")
                    };
                    self.refresh_from_backend();
                }
            }
        }
        // Avoid rendering all streamed updates in one frame when producers are
        // faster than UI paint; keep draining in chunks across repaints.
        if processed == MAX_TASK_RESULTS_PER_FRAME {
            ui.ctx().request_repaint();
        }

        // ── Release a small batch of frames per repaint ───────────────────────
        // Keeps the progress bar visibly advancing. Remaining frames trigger
        // another repaint.
        const MAX_FRAMES_PER_REPAINT: usize = 4;
        for _ in 0..MAX_FRAMES_PER_REPAINT {
            let Some((tab_idx, instance_order, frame_in_instance, frame, sop_uid)) =
                self.frame_inbox.pop_front()
            else {
                break;
            };
            if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                && let TabContent::Mpr { viewer, .. } = &mut tab.content
            {
                viewer.add_frame_with_order(frame, instance_order, frame_in_instance, sop_uid);
            }
        }

        // ── Finalize tabs whose Done arrived and whose inbox is now empty ─────
        let finalized: Vec<usize> = self
            .pending_done
            .iter()
            .filter(|&&idx| self.frame_inbox.iter().all(|(i, _, _, _, _)| *i != idx))
            .copied()
            .collect();
        for tab_idx in finalized {
            self.pending_done.remove(&tab_idx);
            if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                && let TabContent::Mpr {
                    loading, viewer, ..
                } = &mut tab.content
            {
                // Hand off the heavy build to a background thread so
                // the UI stays responsive (the spinner keeps animating).
                let (frames, order, spacing_mm, iop, modality, sop_uids) =
                    viewer.prepare_for_build();
                let tx = self.task_tx.clone();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    // Compute slice normal from IOP via cross product of
                    // the row and column direction cosines.  Falls back
                    // to (0,0,1) when IOP is absent.
                    let normal: [f32; 3] = if let Some(o) = iop {
                        let r = [o[0], o[1], o[2]];
                        let c = [o[3], o[4], o[5]];
                        [
                            r[1] * c[2] - r[2] * c[1],
                            r[2] * c[0] - r[0] * c[2],
                            r[0] * c[1] - r[1] * c[0],
                        ]
                    } else {
                        [0.0, 0.0, 1.0]
                    };

                    // Sort by IPP · normal (ascending = inferior → superior).
                    // Falls back to (instance_order, frame_in_instance) when
                    // IPP is missing.  Carry sop_uids through the sort so
                    // the final Vec aligns with volume Z indices.
                    let mut combined: Vec<_> =
                        frames.into_iter().zip(order).zip(sop_uids).collect();
                    combined.sort_by(|((fa, oa), _), ((fb, ob), _)| {
                        use crate::model::RawFrame;
                        let ta = match fa {
                            RawFrame::Gray {
                                image_position: Some(p),
                                ..
                            } => Some(p[0] * normal[0] + p[1] * normal[1] + p[2] * normal[2]),
                            _ => None,
                        };
                        let tb = match fb {
                            RawFrame::Gray {
                                image_position: Some(p),
                                ..
                            } => Some(p[0] * normal[0] + p[1] * normal[1] + p[2] * normal[2]),
                            _ => None,
                        };
                        match (ta, tb) {
                            (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or_else(|| oa.cmp(ob)),
                            _ => oa.cmp(ob),
                        }
                    });
                    let sorted_sop_uids: Vec<String> =
                        combined.iter().map(|(_, s)| s.clone()).collect();
                    let sorted: Vec<_> = combined.into_iter().map(|((f, _), _)| f).collect();
                    let total = sorted.len();
                    // Extract origin IPP from the first spatially-sorted frame so the
                    // primary volume's patient-coordinate math works for the REG overlay.
                    let origin = sorted.first().and_then(|f| {
                        if let crate::model::RawFrame::Gray {
                            image_position: Some(p),
                            ..
                        } = f
                        {
                            Some(*p)
                        } else {
                            None
                        }
                    });
                    // Report progress at most ~50 times to avoid flooding the channel.
                    // Sender is not Sync, so wrap it in a Mutex for multi-thread access.
                    let step = (total / 50).max(1);
                    let tx_prog = std::sync::Arc::new(std::sync::Mutex::new(tx.clone()));
                    let ctx_prog = ctx.clone();
                    let volume = crate::model::ImageVolume::build(
                        &sorted,
                        spacing_mm,
                        origin,
                        iop,
                        modality,
                        move |done| {
                            if done % step == 0 || done == total {
                                if let Ok(guard) = tx_prog.lock() {
                                    let _ = guard.send(TaskResult::MprBuildProgress {
                                        tab_idx,
                                        done,
                                        total,
                                    });
                                }
                                ctx_prog.request_repaint();
                            }
                        },
                    );
                    if let Some(volume) = volume {
                        let _ = tx.send(TaskResult::MprVolumeReady { tab_idx, volume });
                        let _ = tx.send(TaskResult::MprSliceSopUids {
                            tab_idx,
                            sop_uids: sorted_sop_uids,
                        });
                        ctx.request_repaint();
                    }
                });
                *loading = true; // stays loading until MprVolumeReady arrives
                self.status = "Building MPR volume…".to_owned();
            }
        }

        if !self.frame_inbox.is_empty() || !self.pending_done.is_empty() {
            ui.ctx().request_repaint();
        }
    }
}
