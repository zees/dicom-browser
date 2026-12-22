use super::DicomBrowserApp;
use super::types::TaskResult;

mod archive_cache;
mod attr_saved;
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
    /// only *marks* a tab done (`tab_pending.done.insert`) when `SeriesViewerDone`
    /// arrives, buffering frames into `tab_pending.frame_inbox` as they stream in;
    /// `release_pending_frames` then hands that whole buffer to the viewers;
    /// only once a "done" tab's inbox is fully empty does
    /// `finalize_completed_mpr_builds` spawn the volume-build thread. Do not
    /// reorder these calls, and do not move the drain/release/finalize split
    /// point without re-verifying this ordering still holds.
    pub(super) fn process_background_results(&mut self, ui: &mut egui::Ui) {
        // ── Top-level query check-in watchdog ─────────────────────────────────
        // A long-running query is never cancelled here: once its check-in comes
        // due the tab raises the "keep waiting?" prompt (rendered in
        // `shell::browser_body`) while the worker keeps running untouched.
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
        self.finalize_completed_mpr_builds();

        if !self.tab_pending.frame_inbox.is_empty() || !self.tab_pending.done.is_empty() {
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
                TaskResult::WorkerPanicked { name, message } => {
                    self.status = format!("Internal error in {name}: {message} (see the log)");
                }
                TaskResult::TraceBatch { tab_id, batch } => self.on_trace_batch(tab_id, *batch),
                TaskResult::TraceLiveProbed(a) => self.on_trace_live_probed(a),
                TaskResult::TraceStatus(text) => self.status = text,
                TaskResult::UpdateChecked(result) => self.on_update_checked(result),
                TaskResult::TraceLiveStarted { tab_id, warnings } => {
                    self.on_trace_live_started(tab_id, warnings)
                }
                TaskResult::TraceLiveFailed { tab_id, message } => {
                    self.on_trace_live_failed(tab_id, message)
                }
                TaskResult::TraceRightsGranted { tab_id, result } => {
                    self.on_trace_rights_granted(tab_id, result)
                }
                TaskResult::ExternalOpenPaths { paths, focus } => {
                    self.on_external_open_paths(paths, focus, ui)
                }
                TaskResult::PhantomSourceReady {
                    tab_id,
                    purpose,
                    result,
                } => self.phantom_source_ready(tab_id, purpose, result),
                TaskResult::PdfExternalOpened { result } => {
                    self.status = match result {
                        Ok(msg) => msg,
                        Err(e) => format!("Open in PDF viewer: {e}"),
                    };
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
                TaskResult::DropCopied {
                    target_browser_id,
                    scopes,
                    done,
                    errors,
                } => self.on_drop_copied(target_browser_id, &scopes, done, errors, ui.ctx()),
                TaskResult::DropImportProgress { id, phase, files } => {
                    self.on_drop_import_progress(id, phase, files)
                }
                TaskResult::DropImportExtracted { id, extracted } => {
                    self.on_drop_import_extracted(id, extracted)
                }
                TaskResult::DropImportScanned { id, result } => {
                    self.on_drop_import_scanned(id, result)
                }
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
                ),
                TaskResult::PatientsLoaded {
                    browser_id,
                    query_gen,
                    result,
                } => self.on_patients_loaded(browser_id, query_gen, result, ui),
                TaskResult::QueryStudyFetched {
                    browser_id,
                    query_gen,
                    result,
                    target,
                } => self.on_query_study_fetched(browser_id, query_gen, result, target),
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
                } => self.on_series_stream_done(browser_id, query_gen, &study, result),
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
                ),
                TaskResult::InstanceFileReady {
                    tab_id,
                    series_desc,
                    inst_num,
                    result,
                    edit_path,
                    raw,
                } => self.on_instance_file_ready(
                    tab_id,
                    series_desc,
                    inst_num,
                    result,
                    edit_path,
                    raw,
                ),
                TaskResult::AttributeSaved { tab_id, result } => {
                    self.on_attribute_saved(tab_id, result)
                }
                TaskResult::SeriesViewerWl { tab_id, wc, ww } => {
                    self.on_series_viewer_wl(tab_id, wc, ww)
                }
                TaskResult::SeriesViewerTotal { tab_id, total } => {
                    self.on_series_viewer_total(tab_id, total)
                }
                TaskResult::SeriesViewerRetrieveProgress {
                    tab_id,
                    retrieved,
                    total,
                } => self.on_series_viewer_retrieve_progress(tab_id, retrieved, total),
                TaskResult::SeriesViewerFrame {
                    tab_id,
                    instance_order,
                    frame_in_instance,
                    frame,
                    sop_uid,
                } => self.on_series_viewer_frame(
                    tab_id,
                    instance_order,
                    frame_in_instance,
                    frame,
                    sop_uid,
                ),
                TaskResult::SeriesViewerError { tab_id, error } => {
                    self.on_series_viewer_error(tab_id, error)
                }
                TaskResult::SeriesViewerWarning { tab_id, message } => {
                    self.on_series_viewer_warning(tab_id, message)
                }
                TaskResult::SeriesViewerDone { tab_id } => self.on_series_viewer_done(tab_id),
                TaskResult::SeriesViewerSpacing { tab_id, spacing_mm } => {
                    self.on_series_viewer_spacing(tab_id, spacing_mm)
                }
                TaskResult::SeriesViewerIop { tab_id, iop } => {
                    self.on_series_viewer_iop(tab_id, iop)
                }
                TaskResult::SeriesViewerPatientPosition {
                    tab_id,
                    patient_position,
                } => self.on_series_viewer_patient_position(tab_id, patient_position),
                TaskResult::SeriesViewerModality { tab_id, modality } => {
                    self.on_series_viewer_modality(tab_id, modality)
                }
                TaskResult::SeriesViewerMrAcquisition { tab_id, mr } => {
                    self.on_series_viewer_mr_acquisition(tab_id, mr)
                }
                TaskResult::SeriesViewerNativeRef {
                    tab_id,
                    instance,
                    modality,
                    frame_of_reference_uid,
                } => self.on_series_viewer_native_ref(
                    tab_id,
                    instance,
                    modality,
                    frame_of_reference_uid,
                ),
                TaskResult::MprBuildProgress {
                    tab_id,
                    done,
                    total,
                } => self.on_mpr_build_progress(tab_id, done, total),
                TaskResult::MprBuildStage { tab_id, label } => {
                    self.on_mpr_build_stage(tab_id, label)
                }
                TaskResult::MprVolumeReady { tab_id, volume } => {
                    self.on_mpr_volume_ready(tab_id, volume)
                }
                TaskResult::MprSliceSopUids { tab_id, sop_uids } => {
                    self.on_mpr_slice_sop_uids(tab_id, sop_uids)
                }
                TaskResult::Structures3DReady {
                    tab_id,
                    structures,
                    label,
                } => self.on_structures3d_ready(tab_id, structures, label),
                TaskResult::DoseOverlayReady {
                    tab_id,
                    overlay,
                    dose_comment,
                } => self.on_dose_overlay_ready(tab_id, overlay, dose_comment),
                TaskResult::DoseSelectionReady {
                    tab_id,
                    overlay,
                    decoded,
                    shown_indices,
                    label,
                } => self.on_dose_selection_ready(tab_id, overlay, decoded, shown_indices, label),
                TaskResult::DosePlacementReady {
                    tab_id,
                    placement,
                    as_primary,
                } => self.on_dose_placement_ready(tab_id, placement, as_primary),
                TaskResult::RtTabLabel { tab_id, label } => self.on_rt_tab_label(tab_id, label),
                TaskResult::RtPlanReady {
                    tab_id,
                    plan,
                    image_refs,
                } => self.on_rt_plan_ready(tab_id, plan, image_refs),
                TaskResult::RtPlanForMlcTab { tab_id, plan } => {
                    self.on_rt_plan_for_mlc_tab(tab_id, plan)
                }
                TaskResult::DoseRefOverviewReady { tab_id, overview } => {
                    self.on_dose_ref_overview_ready(tab_id, overview)
                }
                TaskResult::FhirResourceReady { tab_id, result } => {
                    self.on_fhir_resource_ready(tab_id, result)
                }
                TaskResult::ReferencesLoaded {
                    browser_id,
                    sop_uid,
                    result,
                } => self.on_references_loaded(browser_id, sop_uid, result),
                TaskResult::RegParsed {
                    tab_id,
                    backend,
                    primary_series_uid,
                    primary_study_uid,
                } => self.on_reg_parsed(tab_id, backend, primary_series_uid, primary_study_uid),
                TaskResult::RegSecondaryVolumeReady {
                    tab_id,
                    volume,
                    iop,
                    mapping,
                    wc,
                    ww,
                } => self.on_reg_secondary_volume_ready(tab_id, volume, iop, mapping, wc, ww),
                TaskResult::BaseImageSetsReady { tab_id, sets } => {
                    self.on_base_image_sets_ready(tab_id, sets)
                }
                TaskResult::BaseImageSetLoaded {
                    tab_id,
                    series_uid,
                    result,
                } => self.on_base_image_set_loaded(tab_id, series_uid, result),
                TaskResult::RtImageReady {
                    tab_id,
                    sop_uid,
                    image,
                } => self.on_rt_image_loaded(tab_id, sop_uid, Ok(*image)),
                TaskResult::RtImageFailed {
                    tab_id,
                    sop_uid,
                    error,
                } => self.on_rt_image_loaded(tab_id, sop_uid, Err(error)),
                TaskResult::RtImageSetTotal { tab_id, total } => {
                    self.on_rt_image_set_total(tab_id, total)
                }
                TaskResult::RtImageSetItem { tab_id, item } => {
                    self.on_rt_image_set_item(tab_id, *item)
                }
                TaskResult::RtImageSetFailed {
                    tab_id,
                    sop_uid,
                    error,
                } => self.on_rt_image_set_failed(tab_id, sop_uid, error),
                TaskResult::RtImageSetDone { tab_id, error } => {
                    self.on_rt_image_set_done(tab_id, error)
                }
                TaskResult::RegViewerError { tab_id, error } => {
                    self.on_reg_viewer_error(tab_id, error)
                }
                TaskResult::RegViewerStatus { tab_id, message } => {
                    self.on_reg_viewer_status(tab_id, message)
                }
                TaskResult::DiffViewerReady {
                    tab_id,
                    result: boxed_result,
                } => self.on_diff_viewer_ready(tab_id, boxed_result),
                TaskResult::RtBundlesCached { tab_id, update } => {
                    self.on_rt_bundles_cached(tab_id, update)
                }
                TaskResult::RtBundlesProgress { tab_id, update } => {
                    self.on_rt_bundles_progress(tab_id, update)
                }
                TaskResult::RtBundlesPhase2 { tab_id, update } => {
                    self.on_rt_bundles_phase2(tab_id, update)
                }
                TaskResult::ObjectDownload {
                    tab_id,
                    sop_uid,
                    download,
                } => self.on_object_download(tab_id, sop_uid, download),
                TaskResult::RtBundlePreviewPass {
                    tab_id,
                    generation,
                    pass,
                    previews,
                    details,
                } => self.on_rt_bundle_preview_pass(tab_id, generation, pass, previews, details),
                TaskResult::RtBundlesTransfer {
                    tab_id,
                    generation,
                    transfer,
                } => self.on_rt_bundles_transfer(tab_id, generation, transfer),
                TaskResult::RtBundlesError {
                    tab_id,
                    generation,
                    message,
                } => self.on_rt_bundles_error(tab_id, generation, message),
                TaskResult::SeriesOverviewRows {
                    tab_id,
                    generation,
                    replace,
                    rows,
                    study_uid,
                    tree_series,
                } => self.on_series_overview_rows(
                    tab_id,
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
                    tab_id,
                    generation,
                    study_uids,
                } => self.on_series_overview_refresh_done(tab_id, generation, &study_uids),
                TaskResult::SeriesOverviewQueryDone {
                    tab_id,
                    generation,
                    live_uids,
                    error,
                } => self.on_series_overview_query_done(tab_id, generation, live_uids, error),
                TaskResult::SeriesOverviewRegistrations {
                    tab_id,
                    generation,
                    batch,
                } => self.on_series_overview_registrations(tab_id, generation, batch),
                TaskResult::SeriesOverviewThumb {
                    tab_id,
                    generation,
                    series_uid,
                    thumb,
                    sop_uid,
                } => self.on_series_overview_thumb(tab_id, generation, series_uid, thumb, sop_uid),
                TaskResult::SeriesOverviewThumbsDone {
                    tab_id,
                    generation,
                    pool_id,
                } => self.on_series_overview_thumbs_done(tab_id, generation, pool_id),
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
                TaskResult::ReferenceClosureReady {
                    target,
                    complete_image_series,
                    result,
                } => match target {
                    super::reference_selection_worker::ClosureTarget::SelectionTab(tab) => {
                        self.on_reference_closure_ready(tab, complete_image_series, result)
                    }
                    super::reference_selection_worker::ClosureTarget::Drop(id) => {
                        self.on_drop_closure_ready(id, complete_image_series, result)
                    }
                },
                TaskResult::DeleteDone {
                    browser_id,
                    deleted,
                    failed,
                } => self.on_delete_done(browser_id, deleted, failed),
                TaskResult::AnonymizeDone {
                    browser_id,
                    written,
                    failed,
                    rewrite,
                } => self.on_anonymize_done(browser_id, written, failed, rewrite),
            }
        }
        // Out of budget with messages possibly still queued: come straight back
        // for them instead of waiting for the next input or worker repaint.
        if budget_spent {
            ui.ctx().request_repaint();
        }
    }
}
