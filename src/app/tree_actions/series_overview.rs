//! Running, stopping and acting on the Series Overview half of the combined
//! Patient Overview tab (plan-39).

use std::sync::Arc;

use log::info;

use crate::backend::QueryCancel;
use crate::model::SeriesOverviewState;
use crate::preview_cache::PreviewCache;
use crate::ui::series_overview::SeriesOverviewAction;

use super::super::DicomBrowserApp;
use super::super::series_overview::{
    SeriesMeta, SeriesOverviewRequest, StudyScope, ThumbQueue, resume_thumbnails,
    run_series_overview_worker,
};
use super::super::types::{PendingNavigation, TabContent};

impl DicomBrowserApp {
    /// Run the Series Overview half of `tab_idx`'s combined tab over
    /// `studies`. Always a fresh run — unlike RT Bundles, Series Overview has
    /// no cache-preserving "same scope" path: it simply replaces what was
    /// there, matching its existing behavior before plan-39.
    pub(in crate::app) fn run_series_overview_for_tab(
        &mut self,
        tab_idx: usize,
        studies: Vec<StudyScope>,
        ctx: &egui::Context,
    ) {
        let Some(tab) = self.instance_tabs.get_mut(tab_idx) else {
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

        // A fresh run supersedes anything still in flight for this half.
        if let Some(cancel) = series_cancel.take() {
            cancel.cancel();
        }
        if let Some(queue) = series_queue.take() {
            queue.close();
        }
        viewer.series_textures.clear();
        let generation = viewer.series.as_ref().map_or(0, |s| s.generation) + 1;
        *series_pool_id += 1;
        let pool_id = *series_pool_id;

        let queue = Arc::new(ThumbQueue::new());
        let cancel = QueryCancel::new();
        // Whatever filter / sort / layout the user last set carries over to the
        // new scope: re-opening the overview must not silently throw their
        // chosen view away.
        let view = viewer
            .series
            .as_ref()
            .map(|s| s.view.clone())
            .unwrap_or_default();
        let patient_id = viewer.patient_id.clone();
        let mut state = SeriesOverviewState::new(generation);
        state.view = view;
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
            tab_idx,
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
        tab_idx: usize,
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
                let Some(tab) = self.instance_tabs.get(tab_idx) else {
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
                if let Some(tab) = self.instance_tabs.get_mut(tab_idx)
                    && let TabContent::PatientOverview { series_queue, .. } = &mut tab.content
                    && let Some(queue) = series_queue.take()
                {
                    queue.close();
                }
                self.status = "Series overview: thumbnail fetching stopped".to_owned();
            }
            SeriesOverviewAction::Resume => self.resume_series_overview(tab_idx, ui.ctx()),
        }
    }

    /// Pick the remaining thumbnails back up after a Stop.
    ///
    /// A stopped run's queue is gone, so this rebuilds one from the rows still
    /// waiting and starts a fresh pool over it — no metadata re-query, and
    /// nothing already fetched is refetched.
    fn resume_series_overview(&mut self, tab_idx: usize, ctx: &egui::Context) {
        let Some(tab) = self.instance_tabs.get_mut(tab_idx) else {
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
        let items: Vec<_> = series
            .rows
            .iter()
            .filter(|r| r.thumb.is_outstanding())
            .map(|r| super::super::series_overview::QueueItem {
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
            .collect();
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
                tab_idx,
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
