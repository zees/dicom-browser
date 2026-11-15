//! Running, stopping and acting on the Series Overview half of the combined
//! Patient Overview tab (plan-39).

use std::collections::HashMap;
use std::sync::Arc;

use log::info;

use crate::backend::{QueryCancel, is_image_modality, is_spatial_reg};
use crate::model::{SeriesOverviewPhase, SeriesOverviewState};
use crate::preview_cache::PreviewCache;
use crate::ui::series_overview::SeriesOverviewAction;

use super::super::DicomBrowserApp;
use super::super::series_overview::{
    RegistrationScanRequest, SeriesMeta, SeriesOverviewRequest, SeriesRef, StudyScope, ThumbQueue,
    refresh_studies, resume_thumbnails, run_registration_scan, run_series_overview_worker,
};
use super::super::types::{PendingNavigation, TabContent, TabId};

impl DicomBrowserApp {
    /// Run the Series Overview half of `tab_id`'s combined tab over
    /// `studies`. Always a fresh run — unlike RT Bundles, Series Overview has
    /// no cache-preserving "same scope" path: it simply replaces what was
    /// there, matching its existing behavior before plan-39.
    pub(in crate::app) fn run_series_overview_for_tab(
        &mut self,
        tab_id: TabId,
        studies: Vec<StudyScope>,
        ctx: &egui::Context,
    ) {
        let default_view = self.series_overview_view;
        let default_density = self.timeline_density;
        let Some(tab) = self.tab_by_id_mut(tab_id) else {
            return;
        };
        let TabContent::PatientOverview {
            viewer,
            backend,
            archive_key,
            series_scope,
            series_refreshing,
            series_queue,
            series_cancel,
            series_pool_id,
            series_reg_cancel,
            ..
        } = &mut tab.content
        else {
            return;
        };

        // A fresh run supersedes anything still in flight for this half.
        if let Some(cancel) = series_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = series_reg_cancel.take() {
            cancel.cancel();
        }
        if let Some(queue) = series_queue.take() {
            queue.close();
        }
        viewer.series_textures.clear();
        *series_scope = studies.iter().map(|s| s.uid.clone()).collect();
        series_refreshing.clear();
        let generation = viewer.series.as_ref().map_or(0, |s| s.generation) + 1;
        *series_pool_id += 1;
        let pool_id = *series_pool_id;

        let queue = Arc::new(ThumbQueue::new());
        let cancel = QueryCancel::new();
        // A fresh tab opens with the Settings defaults. Whatever filter /
        // sort / layout / density the user last set carries over to the new
        // scope: re-opening the overview must not silently throw their chosen
        // view away.
        let first_run = viewer.series.is_none();
        let (view, density) = viewer.series.as_ref().map_or_else(
            || {
                let view = crate::model::OverviewViewOptions {
                    view: default_view,
                    ..Default::default()
                };
                (view, default_density)
            },
            |s| (s.view.clone(), s.timeline_density),
        );
        let patient_id = viewer.patient_id.clone();
        let mut state = SeriesOverviewState::new(generation);
        state.view = view;
        state.default_view = default_view;
        state.timeline_density = density;
        // A freshly opened tab leads with the registration view when the
        // patient has any REG — that is the more telling picture then. Not
        // when the user chose one of the special views as their default: that
        // choice is explicit and stands.
        state.prefer_registrations = first_run && default_view.can_group_by_study();
        viewer.series = Some(state);
        *series_queue = Some(Arc::clone(&queue));
        *series_cancel = Some(cancel.clone());

        let backend = Arc::clone(backend);
        let archive_key = archive_key.clone();
        self.status = format!("Series overview: querying {} study(ies)…", studies.len());

        info!(
            "[series_overview] starting for patient {patient_id} over {} study(ies)",
            studies.len()
        );
        run_series_overview_worker(SeriesOverviewRequest {
            backend,
            tab_id,
            generation,
            pool_id,
            archive_key,
            patient_id,
            studies,
            thumb_px: self.series_preview_thumb_px,
            parallelism: self.series_preview_parallel,
            cancel,
            queue,
            cache: PreviewCache::open_default(),
            tx: self.task_tx.clone(),
            ctx: ctx.clone(),
        });
    }

    pub(in crate::app) fn handle_series_overview_action(
        &mut self,
        tab_id: TabId,
        action: SeriesOverviewAction,
        ui: &mut egui::Ui,
    ) {
        match action {
            SeriesOverviewAction::Select {
                study_uid,
                series_uid,
            } => {
                // Go through the address navigation path rather than tree
                // indices: this is the route for a card whose study is not in
                // the tree yet, so there is no `(pi, si, ri)` to use. Resolved
                // against the browser tab this overview was opened from, not
                // necessarily the one currently active.
                let Some(tab) = self.tab_by_id(tab_id) else {
                    return;
                };
                let TabContent::PatientOverview { browser_id, .. } = &tab.content else {
                    return;
                };
                let Some(bi) = self.browser_idx_by_id(*browser_id) else {
                    return;
                };
                self.browser_tabs[bi].pending_navigation = Some(PendingNavigation::Remote {
                    study_uid: Some(study_uid),
                    series_uid: Some(series_uid),
                    sop_uid: None,
                });
                self.try_progress_pending_navigation(bi, ui.ctx());
            }
            SeriesOverviewAction::Stop => {
                // Only the thumbnail pool — the series query, if still running,
                // is what the user actually came for.
                if let Some(tab) = self.tab_by_id_mut(tab_id)
                    && let TabContent::PatientOverview { series_queue, .. } = &mut tab.content
                    && let Some(queue) = series_queue.take()
                {
                    queue.close();
                }
                self.status = "Series overview: thumbnail fetching stopped".to_owned();
            }
            // Applied inside the combined tab (`ui::patient_overview`), which
            // owns both halves; it never reaches the app.
            SeriesOverviewAction::SelectRtBundle(_) => {}
            SeriesOverviewAction::Resume => self.resume_series_overview(tab_id, ui.ctx()),
            SeriesOverviewAction::Rescan => self.rescan_series_overview_for_tab(tab_id, ui.ctx()),
            SeriesOverviewAction::OpenRegistration {
                pi,
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
            } => {
                // `pi` indexes the browser tab this overview was opened from,
                // so make that tab active first — as card tree actions do.
                let Some(tab) = self.tab_by_id(tab_id) else {
                    return;
                };
                let TabContent::PatientOverview { browser_id, .. } = &tab.content else {
                    return;
                };
                let Some(bi) = self.browser_idx_by_id(*browser_id) else {
                    self.status = "The browser tab this overview came from is closed.".to_owned();
                    return;
                };
                self.activate_browser_tab(bi);
                self.open_registration_view_by_uid(
                    pi,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                    ui.ctx(),
                );
            }
        }
    }

    /// Start a registration scan over whatever this tab has not scanned yet
    /// (plan-44).
    ///
    /// One scan runs per tab at a time, and each result calls this again: first
    /// the REG series, then — only once some REG turns out to name a bare frame
    /// of reference — the frames of the image series. Both sets only grow, so
    /// the loop ends. Waits for the series list to be complete, since until then
    /// "every REG series" is not known.
    pub(in crate::app) fn pick_up_registrations(&mut self, tab_id: TabId, ctx: &egui::Context) {
        let Some(tab) = self.tab_by_id_mut(tab_id) else {
            return;
        };
        let TabContent::PatientOverview {
            viewer,
            backend,
            archive_key,
            series_reg_cancel,
            ..
        } = &mut tab.content
        else {
            return;
        };
        let patient_id = viewer.patient_id.clone();
        let Some(series) = viewer.series.as_mut() else {
            return;
        };
        if series.phase != SeriesOverviewPhase::Ready {
            return;
        }
        let generation = series.generation;
        let reg = &mut series.registrations;
        if reg.scanning {
            return;
        }

        let series_ref = |r: &crate::model::SeriesPreviewRow| SeriesRef {
            study_uid: r.study_instance_uid.clone(),
            series_uid: r.series_instance_uid.clone(),
            modality: r.modality.clone(),
        };
        // A REG series is scanned again when its instance count moves: a new
        // registration was added to it.
        let mut reg_series = Vec::new();
        for row in &series.rows {
            if is_spatial_reg(&row.modality)
                && reg.scanned_reg_series.get(&row.series_instance_uid) != Some(&row.instance_count)
            {
                reg.scanned_reg_series
                    .insert(row.series_instance_uid.clone(), row.instance_count);
                reg_series.push(series_ref(row));
            }
        }
        let mut frame_series = Vec::new();
        if reg_series.is_empty() && reg.needs_frames() {
            for row in &series.rows {
                if is_image_modality(&row.modality)
                    && !reg.series_frames.contains_key(&row.series_instance_uid)
                    && reg.frames_requested.insert(row.series_instance_uid.clone())
                {
                    frame_series.push(series_ref(row));
                }
            }
        }
        if reg_series.is_empty() && frame_series.is_empty() {
            return;
        }
        reg.scanning = true;

        let cancel = series_reg_cancel
            .get_or_insert_with(QueryCancel::new)
            .clone();
        let backend = Arc::clone(backend);
        let archive_key = archive_key.clone();
        info!(
            "[series_overview] registration scan: {} REG series, {} frame(s) of reference",
            reg_series.len(),
            frame_series.len()
        );
        run_registration_scan(RegistrationScanRequest {
            backend,
            tab_id,
            generation,
            archive_key,
            patient_id,
            reg_series,
            frame_series,
            cancel,
            cache: PreviewCache::open_default(),
            tx: self.task_tx.clone(),
            ctx: ctx.clone(),
        });
    }

    /// The Series half's ↻: a cold rebuild of this tab's own scope.
    ///
    /// Distinct from both its neighbours. `refresh_series_overview_studies` is
    /// a diff the change feed asked for; the shared Reload banner is for a
    /// *scope* that changed, which has to re-query the tree first because the
    /// scope is built from it. Here the scope is unchanged and the tree is
    /// fine — what is suspect is everything cached beneath it.
    ///
    /// So the patient's cached rows are dropped before the re-run. Without
    /// that, the re-run would re-query the metadata and then paint the very
    /// same thumbnails back: `PreviewCache` is keyed by series UID and its
    /// parsed registrations by SOP UID, neither of which moves when an object
    /// is edited in place — which is precisely the case this button exists
    /// for.
    pub(in crate::app) fn rescan_series_overview_for_tab(
        &mut self,
        tab_id: TabId,
        ctx: &egui::Context,
    ) {
        // Everything the re-run needs, gathered before anything is mutated —
        // `run_series_overview_for_tab` replaces the state this reads.
        let Some(tab) = self.tab_by_id(tab_id) else {
            return;
        };
        let TabContent::PatientOverview {
            viewer,
            browser_id,
            archive_key,
            series_scope,
            ..
        } = &tab.content
        else {
            return;
        };
        let Some(series) = viewer.series.as_ref() else {
            return; // this half has not been run at all
        };
        // The button is disabled while a sweep runs; a stray action from the
        // same frame must not start a second one.
        if series.phase == SeriesOverviewPhase::QueryingSeries {
            return;
        }
        let scope = series_scope.clone();
        if scope.is_empty() {
            return;
        }
        let browser_id = *browser_id;
        let archive_key = archive_key.clone();
        let patient_id = viewer.patient_id.clone();
        // A `StudyScope`'s description and date are not re-queried by the
        // worker, so they have to be carried over. The rows on screen already
        // hold them, which keeps the rescan working when the originating
        // browser tab has since been closed.
        let mut described: HashMap<String, (String, String)> = HashMap::new();
        for row in &series.rows {
            described
                .entry(row.study_instance_uid.clone())
                .or_insert_with(|| (row.study_description.clone(), row.study_date.clone()));
        }

        // The tree is the authority where it is still available — the same
        // place `start_patient_overview` read these from.
        if let Some(bi) = self.browser_idx_by_id(browser_id) {
            for s in self.browser_tabs[bi]
                .patients
                .iter()
                .flat_map(|p| p.studies.iter())
                .filter(|s| scope.contains(&s.study_instance_uid))
            {
                described.insert(
                    s.study_instance_uid.clone(),
                    (s.study_description.clone(), s.study_date.clone()),
                );
            }
        }
        let studies: Vec<StudyScope> = scope
            .iter()
            .map(|uid| {
                let (description, date) = described.get(uid).cloned().unwrap_or_default();
                StudyScope {
                    uid: uid.clone(),
                    description,
                    date,
                }
            })
            .collect();

        info!(
            "[series_overview] rescan: dropping cached rows for {} study(ies)",
            studies.len()
        );
        PreviewCache::open_default().forget_studies(&archive_key, &patient_id, &scope);

        self.run_series_overview_for_tab(tab_id, studies, ctx);
        // `run_series_overview_for_tab` has already set the status; say which
        // of the two kinds of run this was.
        self.status = format!("Series overview: rescanning {} study(ies)…", scope.len());
    }

    /// Re-query just these studies and merge the result (plan-43 §5).
    ///
    /// The narrow counterpart to `run_series_overview_for_tab`: no cancel, no
    /// new generation, and `series_textures` is never cleared — unchanged series
    /// keep the textures they already have, which is the whole point of acting
    /// on a diff rather than rebuilding.
    pub(in crate::app) fn refresh_series_overview_studies(
        &mut self,
        tab_id: TabId,
        changed: &[String],
        ctx: &egui::Context,
    ) {
        let Some(tab) = self.tab_by_id_mut(tab_id) else {
            return;
        };
        let TabContent::PatientOverview {
            viewer,
            backend,
            browser_id,
            archive_key,
            series_scope,
            series_refreshing,
            ..
        } = &mut tab.content
        else {
            return;
        };

        let Some(series) = viewer.series.as_ref() else {
            return; // this half has not been run at all
        };
        // The metadata sweep is still enumerating this scope and will see the
        // new series itself; a refresh now would duplicate its queries.
        //
        // The phase, *not* `series_cancel`: that handle is only ever cleared by
        // the next full run starting, so it stays `Some` for the life of the tab
        // and would skip every refresh forever.
        if series.phase == SeriesOverviewPhase::QueryingSeries {
            return;
        }
        let generation = series.generation;

        let wanted: Vec<String> = changed
            .iter()
            .filter(|uid| series_scope.contains(uid))
            .filter(|uid| !series_refreshing.contains(*uid))
            .cloned()
            .collect();
        if wanted.is_empty() {
            return;
        }

        let browser_id = *browser_id;
        let patient_id = viewer.patient_id.clone();
        let backend = Arc::clone(backend);
        let archive_key = archive_key.clone();
        series_refreshing.extend(wanted.iter().cloned());

        // The descriptive fields a series query does not return come from the
        // tree, exactly as `start_patient_overview` collected them.
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return;
        };
        let studies: Vec<StudyScope> = self.browser_tabs[bi]
            .patients
            .iter()
            .flat_map(|p| p.studies.iter())
            .filter(|s| wanted.contains(&s.study_instance_uid))
            .map(|s| StudyScope {
                uid: s.study_instance_uid.clone(),
                description: s.study_description.clone(),
                date: s.study_date.clone(),
            })
            .collect();
        if studies.is_empty() {
            self.clear_series_refreshing(tab_id, &wanted);
            return;
        }

        info!(
            "[series_overview] refreshing {} study(ies) from the change feed",
            studies.len()
        );
        refresh_studies(SeriesOverviewRequest {
            backend,
            tab_id,
            generation,
            pool_id: 0,
            archive_key,
            patient_id,
            studies,
            thumb_px: self.series_preview_thumb_px,
            parallelism: self.series_preview_parallel,
            // Its own handle: a refresh must never be cancelled by, or cancel,
            // the tab's thumbnail pool.
            cancel: QueryCancel::new(),
            queue: Arc::new(ThumbQueue::new()),
            cache: PreviewCache::open_default(),
            tx: self.task_tx.clone(),
            ctx: ctx.clone(),
        });
    }

    /// Drop these studies from the in-flight set.
    pub(in crate::app) fn clear_series_refreshing(&mut self, tab_id: TabId, studies: &[String]) {
        let Some(tab) = self.tab_by_id_mut(tab_id) else {
            return;
        };
        let TabContent::PatientOverview {
            series_refreshing, ..
        } = &mut tab.content
        else {
            return;
        };
        for uid in studies {
            series_refreshing.remove(uid);
        }
    }

    /// Fetch thumbnails for whatever is outstanding, after a refresh merged new
    /// rows in (plan-43 §7).
    ///
    /// Extends the live queue when a pool is still running, and starts one only
    /// when it has drained — two pools on one tab would fetch the same series
    /// twice.
    pub(in crate::app) fn pick_up_new_thumbnails(&mut self, tab_id: TabId, ctx: &egui::Context) {
        let Some(tab) = self.tab_by_id(tab_id) else {
            return;
        };
        let TabContent::PatientOverview {
            viewer,
            series_queue,
            ..
        } = &tab.content
        else {
            return;
        };
        let Some(series) = viewer.series.as_ref() else {
            return;
        };
        // The user stopped fetching; a refresh is not a reason to override that.
        if series.paused {
            return;
        }
        let items = outstanding_items(series);
        if items.is_empty() {
            return;
        }
        if let Some(queue) = series_queue.as_ref() {
            queue.extend(items);
            return;
        }
        self.resume_series_overview(tab_id, ctx);
    }

    /// Pick the remaining thumbnails back up after a Stop.
    ///
    /// A stopped run's queue is gone, so this rebuilds one from the rows still
    /// waiting and starts a fresh pool over it — no metadata re-query, and
    /// nothing already fetched is refetched.
    fn resume_series_overview(&mut self, tab_id: TabId, ctx: &egui::Context) {
        let Some(tab) = self.tab_by_id_mut(tab_id) else {
            return;
        };
        let TabContent::PatientOverview {
            viewer,
            backend,
            archive_key,
            series_queue,
            series_cancel,
            series_pool_id,
            ..
        } = &mut tab.content
        else {
            return;
        };

        let Some(series) = viewer.series.as_ref() else {
            return;
        };
        let generation = series.generation;
        let items = outstanding_items(series);
        if items.is_empty() {
            return;
        }
        let patient_id = viewer.patient_id.clone();

        let queue = Arc::new(ThumbQueue::new());
        let cancel = QueryCancel::new();
        *series_pool_id += 1;
        let pool_id = *series_pool_id;
        *series_queue = Some(Arc::clone(&queue));
        *series_cancel = Some(cancel.clone());

        let backend = Arc::clone(backend);
        let archive_key = archive_key.clone();
        self.status = format!("Series overview: fetching {} thumbnail(s)", items.len());

        resume_thumbnails(
            SeriesOverviewRequest {
                backend,
                tab_id,
                generation,
                pool_id,
                archive_key,
                patient_id,
                studies: Vec::new(),
                thumb_px: self.series_preview_thumb_px,
                parallelism: self.series_preview_parallel,
                cancel,
                queue,
                cache: PreviewCache::open_default(),
                tx: self.task_tx.clone(),
                ctx: ctx.clone(),
            },
            items,
        );
    }
}

/// The rows still waiting on a thumbnail, as queue items.
///
/// Shared by Resume and the change-feed refresh so neither can re-queue a
/// series whose thumbnail is already resolved.
fn outstanding_items(
    series: &crate::model::SeriesOverviewState,
) -> Vec<crate::app::series_overview::QueueItem> {
    series
        .rows
        .iter()
        .filter(|r| r.thumb.is_outstanding())
        .map(|r| crate::app::series_overview::QueueItem {
            series_uid: r.series_instance_uid.clone(),
            study_uid: r.study_instance_uid.clone(),
            modality: r.modality.clone(),
            reported_count: r.instance_count,
            meta: SeriesMeta {
                series_number: r.series_number.clone(),
                series_description: r.series_description.clone(),
                series_date: r.series_date.clone(),
                series_time: r.series_time.clone(),
                study_date: r.study_date.clone(),
                study_description: r.study_description.clone(),
            },
        })
        .collect()
}
