use super::DicomBrowserApp;
use super::types::TaskResult;

mod archive_cache;
mod browser;
mod misc;
mod patient_reload;

pub(in crate::app) use patient_reload::drop_answered_patient_mark;
mod mpr;
mod rt;
mod series_overview;

/// Time `drain_task_results` may spend handling messages in one `ui()` pass —
/// about half a 60 Hz frame, leaving the rest for painting.
const TASK_DRAIN_BUDGET: std::time::Duration = std::time::Duration::from_millis(8);

impl DicomBrowserApp {
    /// Drain the background task channel, release buffered frames, and finalize
    /// completed series/MPR tabs.  Call once per frame at the start of `ui()`.
    ///
    /// The three phases below run in this exact order every call, and that
    /// order is load-bearing (see CLAUDE.md's `SeriesViewerDone`/
    /// `MprVolumeReady` worker-completion-contract note): `drain_task_results`
    /// only *marks* a tab done (`pending_done.insert`) when `SeriesViewerDone`
    /// arrives, buffering frames into `frame_inbox` as they stream in;
    /// `release_pending_frames` then hands that whole buffer to the viewers;
    /// only once a "done" tab's inbox is fully empty does
    /// `finalize_completed_mpr_builds` spawn the volume-build thread. Do not
    /// reorder these calls, and do not move the drain/release/finalize split
    /// point without re-verifying this ordering still holds.
    pub(super) fn process_background_results(&mut self, ui: &mut egui::Ui) {
        // ── Top-level query check-in watchdog ─────────────────────────────────
        // A long-running query is never cancelled here: once its check-in comes
        // due the tab raises the "keep waiting?" prompt (rendered in
        // `app_ui::browser_body`) while the worker keeps running untouched.
        // Clearing `due` pauses the schedule so the prompt fires only once; the
        // user's answer reschedules it or stops the query.
        let now = std::time::Instant::now();
        let mut any_loading = false;
        let mut newly_prompting: Option<usize> = None;
        for (i, tab) in self.browser_tabs.iter_mut().enumerate() {
            if tab.loading_patients
                && let Some(checkin) = tab.query_checkin.as_mut()
                && checkin.due.is_some_and(|due| now >= due)
            {
                checkin.due = None;
                checkin.prompting = true;
                newly_prompting = Some(i);
            }
            any_loading |= tab.loading_patients;
        }
        if let Some(i) = newly_prompting {
            self.status = format!(
                "{} is still querying — keep waiting or stop it in the browser panel",
                self.browser_tabs[i].label()
            );
        }
        // While a query or availability probe is in flight, keep frames coming so
        // check-ins come due on time and results are drained even when the tree
        // spinner is not on screen (e.g. the browser panel is hidden).
        if any_loading {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }

        self.drain_task_results(ui);
        self.apply_partial_patients(ui.ctx());
        self.release_pending_frames();
        self.finalize_completed_mpr_builds(ui);

        if !self.frame_inbox.is_empty() || !self.pending_done.is_empty() {
            ui.ctx().request_repaint();
        }
    }

    /// Drain `task_rx` strictly in arrival order via `try_recv()`, dispatching
    /// each message to its family handler in
    /// `task_handler::{browser,mpr,rt,misc}`, until the channel is empty or
    /// [`TASK_DRAIN_BUDGET`] has been spent.
    ///
    /// A time budget rather than a message count: most messages cost
    /// microseconds (a streamed frame is a queue push), and a count sized for
    /// the rare expensive one held a 112-image load's ~230 messages across
    /// seven repaints. The budget still bounds a burst of expensive ones.
    fn drain_task_results(&mut self, ui: &mut egui::Ui) {
        let started = std::time::Instant::now();
        let mut budget_spent = false;
        loop {
            if started.elapsed() >= TASK_DRAIN_BUDGET {
                budget_spent = true;
                break;
            }
            let result = match self.task_rx.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Empty)
                | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            };
            match result {
                TaskResult::ExternalOpenPaths { paths, focus } => {
                    self.on_external_open_paths(paths, focus, ui)
                }
                TaskResult::PatientsLoadProgress {
                    browser_id,
                    query_gen,
                    processed,
                    total,
                    parsed,
                } => {
                    self.on_patients_load_progress(browser_id, query_gen, processed, total, parsed)
                }
                TaskResult::FolderSynced {
                    browser_ids,
                    update,
                } => self.on_folder_synced(&browser_ids, *update),
                TaskResult::ChangesPolled {
                    browser_ids,
                    scopes,
                    truncated,
                } => self.on_changes_polled(&browser_ids, &scopes, truncated, ui.ctx()),
                TaskResult::CachedTreeLoaded {
                    browser_id,
                    query_gen,
                    patients,
                    fetched_at,
                    complete,
                } => self
                    .on_cached_tree_loaded(browser_id, query_gen, patients, fetched_at, complete),
                TaskResult::ArchiveDeltaApplied {
                    browser_id,
                    query_gen,
                    summary,
                    scopes,
                    fresh,
                } => self
                    .on_archive_delta_applied(browser_id, query_gen, &summary, &scopes, fresh, ui),
                TaskResult::PatientsPartial {
                    browser_id,
                    query_gen,
                    patients,
                } => self.on_patients_partial(browser_id, query_gen, patients),
                TaskResult::StudyReloaded {
                    browser_id,
                    query_gen,
                    study,
                    series,
                    instances,
                } => self.on_study_reloaded(browser_id, query_gen, &study, series, instances),
                TaskResult::PatientReloaded {
                    browser_id,
                    query_gen,
                    patient_id,
                    study_uid,
                    filtered,
                    index_only,
                    result,
                } => self.on_patient_reloaded(
                    browser_id,
                    query_gen,
                    &patient_id,
                    study_uid.as_deref(),
                    filtered,
                    index_only,
                    result,
                    ui.ctx(),
                ),
                TaskResult::PatientsLoaded {
                    browser_id,
                    query_gen,
                    result,
                } => self.on_patients_loaded(browser_id, query_gen, result, ui),
                TaskResult::AvailabilityChecked {
                    browser_id,
                    query_gen,
                    result,
                } => self.on_availability_checked(browser_id, query_gen, result),
                TaskResult::SeriesStreamItem {
                    browser_id,
                    query_gen,
                    study,
                    series,
                } => self.on_series_stream_item(browser_id, query_gen, &study, series),
                TaskResult::SeriesStreamDone {
                    browser_id,
                    query_gen,
                    study,
                    result,
                } => self.on_series_stream_done(browser_id, query_gen, &study, result, ui),
                TaskResult::InstancesLoaded {
                    browser_id,
                    query_gen,
                    study,
                    series_uid,
                    search_gen,
                    result,
                } => self.on_instances_loaded(
                    browser_id,
                    query_gen,
                    &study,
                    &series_uid,
                    search_gen,
                    result,
                    ui,
                ),
                TaskResult::InstanceFileReady {
                    tab_idx,
                    series_desc,
                    inst_num,
                    result,
                } => self.on_instance_file_ready(tab_idx, series_desc, inst_num, result),
                TaskResult::SeriesViewerWl { tab_idx, wc, ww } => {
                    self.on_series_viewer_wl(tab_idx, wc, ww)
                }
                TaskResult::SeriesViewerTotal { tab_idx, total } => {
                    self.on_series_viewer_total(tab_idx, total)
                }
                TaskResult::SeriesViewerRetrieveProgress {
                    tab_idx,
                    retrieved,
                    total,
                } => self.on_series_viewer_retrieve_progress(tab_idx, retrieved, total),
                TaskResult::SeriesViewerFrame {
                    tab_idx,
                    instance_order,
                    frame_in_instance,
                    frame,
                    sop_uid,
                } => self.on_series_viewer_frame(
                    tab_idx,
                    instance_order,
                    frame_in_instance,
                    frame,
                    sop_uid,
                ),
                TaskResult::SeriesViewerError { tab_idx, error } => {
                    self.on_series_viewer_error(tab_idx, error)
                }
                TaskResult::SeriesViewerWarning { tab_idx, message } => {
                    self.on_series_viewer_warning(tab_idx, message)
                }
                TaskResult::SeriesViewerDone { tab_idx } => self.on_series_viewer_done(tab_idx),
                TaskResult::SeriesViewerSpacing {
                    tab_idx,
                    spacing_mm,
                } => self.on_series_viewer_spacing(tab_idx, spacing_mm),
                TaskResult::SeriesViewerIop { tab_idx, iop } => {
                    self.on_series_viewer_iop(tab_idx, iop)
                }
                TaskResult::SeriesViewerPatientPosition {
                    tab_idx,
                    patient_position,
                } => self.on_series_viewer_patient_position(tab_idx, patient_position),
                TaskResult::SeriesViewerModality { tab_idx, modality } => {
                    self.on_series_viewer_modality(tab_idx, modality)
                }
                TaskResult::SeriesViewerMrAcquisition { tab_idx, mr } => {
                    self.on_series_viewer_mr_acquisition(tab_idx, mr)
                }
                TaskResult::SeriesViewerNativeRef {
                    tab_idx,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                    modality,
                } => self.on_series_viewer_native_ref(
                    tab_idx,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                    modality,
                ),
                TaskResult::MprBuildProgress {
                    tab_idx,
                    done,
                    total,
                } => self.on_mpr_build_progress(tab_idx, done, total),
                TaskResult::MprVolumeReady { tab_idx, volume } => {
                    self.on_mpr_volume_ready(tab_idx, volume)
                }
                TaskResult::MprSliceSopUids { tab_idx, sop_uids } => {
                    self.on_mpr_slice_sop_uids(tab_idx, sop_uids)
                }
                TaskResult::Structures3DReady {
                    tab_idx,
                    structures,
                    label,
                } => self.on_structures3d_ready(tab_idx, structures, label),
                TaskResult::DoseOverlayReady {
                    tab_idx,
                    overlay,
                    dose_comment,
                } => self.on_dose_overlay_ready(tab_idx, overlay, dose_comment),
                TaskResult::DoseSelectionReady {
                    tab_idx,
                    overlay,
                    decoded,
                    shown_indices,
                    label,
                } => self.on_dose_selection_ready(tab_idx, overlay, decoded, shown_indices, label),
                TaskResult::RtTabLabel { tab_idx, label } => self.on_rt_tab_label(tab_idx, label),
                TaskResult::RtPlanReady { tab_idx, plan } => self.on_rt_plan_ready(tab_idx, plan),
                TaskResult::RtPlanForMlcTab { tab_idx, plan } => {
                    self.on_rt_plan_for_mlc_tab(tab_idx, plan)
                }
                TaskResult::DoseRefOverviewReady { tab_idx, overview } => {
                    self.on_dose_ref_overview_ready(tab_idx, overview)
                }
                TaskResult::FhirResourceReady { tab_idx, result } => {
                    self.on_fhir_resource_ready(tab_idx, result)
                }
                TaskResult::ReferencesLoaded {
                    browser_id,
                    sop_uid,
                    result,
                } => self.on_references_loaded(browser_id, sop_uid, result),
                TaskResult::RegParsed {
                    tab_idx,
                    backend,
                    primary_series_uid,
                    primary_study_uid,
                    reg_matrix,
                    reg_matrix_inv,
                } => self.on_reg_parsed(
                    tab_idx,
                    backend,
                    primary_series_uid,
                    primary_study_uid,
                    reg_matrix,
                    reg_matrix_inv,
                    ui,
                ),
                TaskResult::RegSecondaryVolumeReady {
                    tab_idx,
                    volume,
                    iop,
                    reg_matrix,
                    reg_matrix_inv,
                    wc,
                    ww,
                } => self.on_reg_secondary_volume_ready(
                    tab_idx,
                    volume,
                    iop,
                    reg_matrix,
                    reg_matrix_inv,
                    wc,
                    ww,
                ),
                TaskResult::BaseImageSetsReady { tab_idx, sets } => {
                    self.on_base_image_sets_ready(tab_idx, sets)
                }
                TaskResult::BaseImageSetLoaded {
                    tab_idx,
                    series_uid,
                    result,
                } => self.on_base_image_set_loaded(tab_idx, series_uid, result),
                TaskResult::RtImageReady {
                    tab_idx,
                    sop_uid,
                    image,
                } => self.on_rt_image_loaded(tab_idx, sop_uid, Ok(*image)),
                TaskResult::RtImageFailed {
                    tab_idx,
                    sop_uid,
                    error,
                } => self.on_rt_image_loaded(tab_idx, sop_uid, Err(error)),
                TaskResult::RegViewerError { tab_idx, error } => {
                    self.on_reg_viewer_error(tab_idx, error)
                }
                TaskResult::RegViewerStatus { tab_idx, message } => {
                    self.on_reg_viewer_status(tab_idx, message)
                }
                TaskResult::DiffViewerReady {
                    tab_idx,
                    result: boxed_result,
                } => self.on_diff_viewer_ready(tab_idx, boxed_result),
                TaskResult::RtBundlesCached { tab_idx, update } => {
                    self.on_rt_bundles_cached(tab_idx, update)
                }
                TaskResult::RtBundlesProgress { tab_idx, update } => {
                    self.on_rt_bundles_progress(tab_idx, update)
                }
                TaskResult::RtBundlesPhase2 { tab_idx, update } => {
                    self.on_rt_bundles_phase2(tab_idx, update)
                }
                TaskResult::ObjectDownload {
                    tab_idx,
                    sop_uid,
                    download,
                } => self.on_object_download(tab_idx, sop_uid, download),
                TaskResult::RtBundlePreviewPass {
                    tab_idx,
                    generation,
                    pass,
                    previews,
                } => self.on_rt_bundle_preview_pass(tab_idx, generation, pass, previews),
                TaskResult::RtBundlesTransfer {
                    tab_idx,
                    generation,
                    transfer,
                } => self.on_rt_bundles_transfer(tab_idx, generation, transfer),
                TaskResult::RtBundlesError {
                    tab_idx,
                    generation,
                    message,
                } => self.on_rt_bundles_error(tab_idx, generation, message),
                TaskResult::SeriesOverviewRows {
                    tab_idx,
                    generation,
                    replace,
                    rows,
                    study_uid,
                    tree_series,
                } => self.on_series_overview_rows(
                    tab_idx,
                    generation,
                    replace,
                    rows,
                    study_uid,
                    tree_series,
                ),
                TaskResult::TreePatientDiscovered {
                    browser_ids,
                    touched_studies,
                    fresh,
                    missing,
                } => {
                    self.on_tree_patient_discovered(&browser_ids, &touched_studies, fresh, &missing)
                }
                TaskResult::TreeSeriesRefreshed {
                    browser_ids,
                    entries,
                } => self.on_tree_series_refreshed(&browser_ids, entries),
                TaskResult::SeriesOverviewRefreshDone {
                    tab_idx,
                    generation,
                    study_uids,
                } => {
                    self.on_series_overview_refresh_done(tab_idx, generation, &study_uids, ui.ctx())
                }
                TaskResult::SeriesOverviewQueryDone {
                    tab_idx,
                    generation,
                    live_uids,
                    error,
                } => self.on_series_overview_query_done(
                    tab_idx,
                    generation,
                    live_uids,
                    error,
                    ui.ctx(),
                ),
                TaskResult::SeriesOverviewRegistrations {
                    tab_idx,
                    generation,
                    batch,
                } => self.on_series_overview_registrations(tab_idx, generation, batch, ui.ctx()),
                TaskResult::SeriesOverviewThumb {
                    tab_idx,
                    generation,
                    series_uid,
                    thumb,
                    sop_uid,
                } => self.on_series_overview_thumb(tab_idx, generation, series_uid, thumb, sop_uid),
                TaskResult::SeriesOverviewThumbsDone {
                    tab_idx,
                    generation,
                    pool_id,
                } => self.on_series_overview_thumbs_done(tab_idx, generation, pool_id),
                TaskResult::ZipExtracted {
                    temp_guard,
                    zip_name,
                } => self.on_zip_extracted(temp_guard, zip_name),
                TaskResult::ZipExtractFailed { error } => self.on_zip_extract_failed(error),
                TaskResult::WorkspaceBundleReady { path, result } => {
                    self.on_workspace_bundle_ready(path, result)
                }
                TaskResult::DeleteSetReady { delete_id, result } => {
                    self.on_delete_set_ready(delete_id, result)
                }
                TaskResult::DeleteDone {
                    browser_id,
                    deleted,
                    failed,
                } => self.on_delete_done(browser_id, deleted, failed),
                TaskResult::AnonymizeDone {
                    browser_id,
                    written,
                    failed,
                } => self.on_anonymize_done(browser_id, written, failed),
            }
        }
        // Out of budget with messages possibly still queued: come straight back
        // for them instead of waiting for the next input or worker repaint.
        if budget_spent {
            ui.ctx().request_repaint();
        }
    }
}
