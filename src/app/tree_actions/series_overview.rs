//! Starting, stopping and acting on the Series Overview.

use std::sync::Arc;

use log::info;

use crate::backend::QueryCancel;
use crate::model::SeriesOverviewState;
use crate::preview_cache::{PreviewCache, archive_key};
use crate::ui::series_overview::SeriesOverviewAction;
use crate::ui::structure_view::StructureViewContent;

use super::super::DicomBrowserApp;
use super::super::series_overview::{
    SeriesMeta, SeriesOverviewRequest, StudyScope, ThumbQueue, resume_thumbnails,
    run_series_overview_worker,
};
use super::super::types::PendingNavigation;

impl DicomBrowserApp {
    /// "Series Overview" on a Patient or Study node: query every series in
    /// scope and build the missing thumbnails.
    pub(in crate::app) fn start_series_overview(
        &mut self,
        pi: usize,
        si: Option<usize>,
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

        let scope_of = |s: &crate::backend::Study| StudyScope {
            uid: s.study_instance_uid.clone(),
            description: s.study_description.clone(),
            date: s.study_date.clone(),
        };
        let studies: Vec<StudyScope> = match si {
            Some(si) => patient.studies.get(si).map(scope_of).into_iter().collect(),
            None => patient.studies.iter().map(scope_of).collect(),
        };
        if studies.is_empty() {
            self.status = "No studies loaded — expand the patient node first.".to_owned();
            return;
        }

        let scope_label = crate::app::tree_actions::overview_scope_label(patient, si);
        let patient_name = patient.patient_name.clone();
        let patient_id = patient.patient_id.clone();

        // A fresh run supersedes anything still in flight for this tab.
        self.browser_tabs[bi].stop_series_overview();
        self.browser_tabs[bi].series_overview_textures.clear();
        self.browser_tabs[bi].series_overview_generation += 1;
        self.browser_tabs[bi].series_overview_pool_id += 1;
        let generation = self.browser_tabs[bi].series_overview_generation;
        let pool_id = self.browser_tabs[bi].series_overview_pool_id;

        let queue = Arc::new(ThumbQueue::new());
        let cancel = QueryCancel::new();
        // Whatever filter / sort / layout the user last set carries over to the
        // new scope: re-opening the overview must not silently throw their
        // chosen view away.
        let view = self.browser_tabs[bi]
            .series_overview_state
            .as_ref()
            .map(|s| s.view.clone())
            .unwrap_or_default();
        let mut state = SeriesOverviewState::new(
            pi,
            patient_name,
            patient_id.clone(),
            scope_label,
            generation,
        );
        state.view = view;
        self.browser_tabs[bi].series_overview_state = Some(state);
        self.browser_tabs[bi].series_overview_queue = Some(Arc::clone(&queue));
        self.browser_tabs[bi].series_overview_cancel = Some(cancel.clone());
        self.browser_tabs[bi].structure_view_content = StructureViewContent::SeriesOverview;
        self.show_structure_view = true;
        self.status = format!("Series overview: querying {} study(ies)…", studies.len());

        info!(
            "[series_overview] starting for patient {patient_id} over {} study(ies)",
            studies.len()
        );
        run_series_overview_worker(SeriesOverviewRequest {
            backend,
            browser_id: self.browser_tabs[bi].id,
            generation,
            pool_id,
            archive_key: archive_key(&connection),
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

    /// Close the Series tab: stop the pool, drop the state and free textures.
    pub(in crate::app) fn close_series_overview(&mut self, bi: usize) {
        self.browser_tabs[bi].stop_series_overview();
        self.browser_tabs[bi].series_overview_state = None;
        self.browser_tabs[bi].series_overview_textures.clear();
        self.browser_tabs[bi].structure_view_content = StructureViewContent::QueryAttributes;
    }

    pub(in crate::app) fn handle_series_overview_action(
        &mut self,
        action: SeriesOverviewAction,
        ui: &mut egui::Ui,
    ) {
        let bi = self.active_browser;
        match action {
            SeriesOverviewAction::Select {
                study_uid,
                series_uid,
            } => {
                // Go through the address navigation path rather than tree
                // indices: this is the route for a card whose study is not in
                // the tree yet, so there is no `(pi, si, ri)` to use.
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
                self.browser_tabs[bi].pause_series_overview_thumbs();
                self.status = "Series overview: thumbnail fetching stopped".to_owned();
            }
            SeriesOverviewAction::Resume => self.resume_series_overview(bi, ui.ctx()),
        }
    }

    /// Pick the remaining thumbnails back up after a Stop.
    ///
    /// A stopped run's queue is gone, so this rebuilds one from the rows still
    /// waiting and starts a fresh pool over it — no metadata re-query, and
    /// nothing already fetched is refetched.
    fn resume_series_overview(&mut self, bi: usize, ctx: &egui::Context) {
        let Some(backend) = self.browser_tabs[bi].backend.as_ref().map(Arc::clone) else {
            return;
        };
        let Some(connection) = self.browser_tabs[bi].connection.clone() else {
            return;
        };
        let Some(state) = self.browser_tabs[bi].series_overview_state.as_ref() else {
            return;
        };
        let generation = state.generation;
        let items: Vec<_> = state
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
        let patient_id = self.browser_tabs[bi]
            .patients
            .get(state.pi)
            .map(|p| p.patient_id.clone())
            .unwrap_or_default();

        let queue = Arc::new(ThumbQueue::new());
        let cancel = QueryCancel::new();
        self.browser_tabs[bi].series_overview_pool_id += 1;
        let pool_id = self.browser_tabs[bi].series_overview_pool_id;
        self.browser_tabs[bi].series_overview_queue = Some(Arc::clone(&queue));
        self.browser_tabs[bi].series_overview_cancel = Some(cancel.clone());
        self.status = format!("Series overview: fetching {} thumbnail(s)", items.len());

        resume_thumbnails(
            SeriesOverviewRequest {
                backend,
                browser_id: self.browser_tabs[bi].id,
                generation,
                pool_id,
                archive_key: archive_key(&connection),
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
