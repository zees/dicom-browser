//! Task results for the Series Overview half of the combined Patient Overview
//! tab (plan-39).
//!
//! Every handler drops results whose `generation` no longer matches the
//! tab's: re-opening the overview for another scope bumps it, so a slow
//! thumbnail from the previous scope cannot land in the new one. `tab_id`
//! routes to the right patient's tab in the first place — a result for a
//! closed tab finds no tab and is dropped the same way.

use std::collections::HashSet;

use crate::model::{
    OverviewViewMode, RegistrationBatch, SeriesOverviewPhase, SeriesOverviewState,
    SeriesPreviewRow, ThumbState, sort_newest_first,
};

use crate::backend::{LoadState, Series, is_spatial_reg};

use super::super::DicomBrowserApp;
use super::super::tab_ids::tab_mut;
use super::super::types::{TabContent, TabId};

impl DicomBrowserApp {
    /// The Series Overview half of a `PatientOverview` tab, but only if this
    /// result is still current.
    fn series_overview_for(
        &mut self,
        tab_id: TabId,
        generation: u64,
    ) -> Option<&mut SeriesOverviewState> {
        let tab = tab_mut(&mut self.instance_tabs, tab_id)?;
        let TabContent::PatientOverview { viewer, .. } = &mut tab.content else {
            return None;
        };
        viewer
            .series
            .as_mut()
            .filter(|s| s.generation == generation)
    }

    /// The browser tab id a `PatientOverview` tab was opened from, if
    /// `tab_id` still names one.
    fn origin_browser_id(&self, tab_id: TabId) -> Option<u64> {
        let tab = self.tab_by_id(tab_id)?;
        let TabContent::PatientOverview { browser_id, .. } = &tab.content else {
            return None;
        };
        Some(*browser_id)
    }

    pub(super) fn on_series_overview_rows(
        &mut self,
        tab_id: TabId,
        generation: u64,
        replace: bool,
        rows: Vec<SeriesPreviewRow>,
        study_uid: String,
        tree_series: Vec<Series>,
    ) {
        if !tree_series.is_empty()
            && let Some(browser_id) = self.origin_browser_id(tab_id)
        {
            self.fill_tree_series(browser_id, &study_uid, tree_series);
        }
        let Some(state) = self.series_overview_for(tab_id, generation) else {
            return;
        };
        if replace {
            state.rows = rows;
        } else {
            merge_study_rows(state, rows);
        }
        sort_newest_first(&mut state.rows);
        apply_registration_preference(state);
        self.refresh_bundle_image_sets_for_overview(tab_id);
    }

    /// A per-study refresh finished (plan-43). Clear the in-flight entries and
    /// fetch thumbnails for whatever it merged in.
    ///
    /// Deliberately *not* a `SeriesOverviewQueryDone`: a partial run has not
    /// enumerated the scope, so it has no authority to drop rows the archive
    /// did not mention.
    pub(super) fn on_series_overview_refresh_done(
        &mut self,
        tab_id: TabId,
        generation: u64,
        study_uids: &[String],
        ctx: &egui::Context,
    ) {
        self.clear_series_refreshing(tab_id, study_uids);
        // A run this old has been superseded by a full re-open; its rows were
        // already dropped by the generation filter, so there is nothing to fetch.
        if self.series_overview_for(tab_id, generation).is_none() {
            return;
        }
        self.pick_up_new_thumbnails(tab_id, ctx);
        // A new REG series, or one that gained an instance, is scanned here.
        self.pick_up_registrations(tab_id, ctx);
    }

    /// A registration scan finished (plan-44): merge it, then start whatever
    /// scan it made necessary — reading frames of reference, once a REG turned
    /// out to name one without images.
    pub(super) fn on_series_overview_registrations(
        &mut self,
        tab_id: TabId,
        generation: u64,
        batch: RegistrationBatch,
        ctx: &egui::Context,
    ) {
        let Some(state) = self.series_overview_for(tab_id, generation) else {
            return;
        };
        let failures = batch.failures.len();
        state.registrations.scanning = false;
        state.registrations.apply(batch);
        if failures > 0 {
            self.status =
                format!("Series overview: {failures} registration read(s) failed — see the log");
        }
        self.pick_up_registrations(tab_id, ctx);
        self.refresh_bundle_image_sets_for_overview(tab_id);
    }

    /// Fill a study's series into the browser tree from the overview's own
    /// query, so acting on a card does not need a second one.
    ///
    /// The overview is opened on a patient whose studies are in the tree but
    /// whose series are loaded lazily, so without this every card of every
    /// unexpanded study would be unaddressable by tree index — which is what
    /// the card menu and the double-click both need.
    ///
    /// Resolves the study by UID rather than trusting an index across a thread
    /// hop, and never touches a study that is already loaded or has a real load
    /// in flight: those own their list, and overwriting it would either
    /// duplicate entries or race the streaming loader.
    fn fill_tree_series(&mut self, browser_id: u64, study_uid: &str, series: Vec<Series>) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return;
        };
        let tab = &mut self.browser_tabs[bi];
        let Some((pi, si)) =
            tab.patients.iter().enumerate().find_map(|(pi, patient)| {
                patient.studies.iter().enumerate().find_map(|(si, study)| {
                    (study.study_instance_uid == study_uid).then_some((pi, si))
                })
            })
        else {
            return; // tree rebuilt under us
        };
        let n = series.len();
        let Some(study) = tab.study_mut(pi, si) else {
            return;
        };
        if study.load_state != LoadState::NotLoaded {
            return;
        }
        study.series = series;
        study.load_state = LoadState::Loaded;
        tab.tree_state.series_open[pi][si] = vec![false; n];
    }

    pub(super) fn on_series_overview_query_done(
        &mut self,
        tab_id: TabId,
        generation: u64,
        live_uids: Vec<String>,
        error: Option<String>,
        ctx: &egui::Context,
    ) {
        let Some(state) = self.series_overview_for(tab_id, generation) else {
            return;
        };
        if let Some(err) = error {
            state.phase = SeriesOverviewPhase::Failed;
            state.error = Some(err.clone());
            self.status = err;
            return;
        }
        // Drop cache-painted rows the archive no longer reports — a series that
        // has since been deleted must not linger as a ghost card.
        let live: HashSet<String> = live_uids.into_iter().collect();
        state.rows.retain(|r| live.contains(&r.series_instance_uid));
        state.phase = SeriesOverviewPhase::Ready;
        apply_registration_preference(state);
        state.prefer_registrations = false;
        let (done, total) = state.progress();
        let n = state.rows.len();
        self.status = if done == total {
            format!("Series overview: {n} series")
        } else {
            format!(
                "Series overview: {n} series, {} thumbnail(s) to build",
                total - done
            )
        };
        // Only now is every REG series of the scope known.
        self.pick_up_registrations(tab_id, ctx);
        self.refresh_bundle_image_sets_for_overview(tab_id);
    }

    pub(super) fn on_series_overview_thumb(
        &mut self,
        tab_id: TabId,
        generation: u64,
        series_uid: String,
        thumb: ThumbState,
        sop_uid: Option<String>,
    ) {
        let Some(state) = self.series_overview_for(tab_id, generation) else {
            return;
        };
        let Some(i) = state.index_of(&series_uid) else {
            return; // row gone (scope changed underneath a in-flight fetch)
        };
        state.rows[i].thumb = thumb;
        if let Some(sop) = sop_uid {
            state.rows[i].thumb_sop_uid = sop;
        }
    }

    pub(super) fn on_series_overview_thumbs_done(
        &mut self,
        tab_id: TabId,
        generation: u64,
        pool_id: u64,
    ) {
        let Some(tab) = tab_mut(&mut self.instance_tabs, tab_id) else {
            return;
        };
        let TabContent::PatientOverview {
            viewer,
            series_queue,
            series_pool_id,
            ..
        } = &mut tab.content
        else {
            return;
        };
        // A pool the user stopped can finish draining *after* Resume started
        // its replacement. Only the pool the tab is actually waiting on may
        // clear the queue handle, or the new pool would look stopped.
        if *series_pool_id != pool_id {
            return;
        }
        let stale = viewer
            .series
            .as_ref()
            .is_none_or(|s| s.generation != generation);
        *series_queue = None;
        if stale {
            return;
        }
        let Some(series) = viewer.series.as_mut() else {
            return;
        };
        // Anything still marked outstanding was cut short by a Stop.
        for row in &mut series.rows {
            if row.thumb.is_outstanding() {
                row.thumb = ThumbState::Pending;
            }
        }
        series.phase = SeriesOverviewPhase::Ready;
    }
}

/// Merge one study's live rows into the state, by series UID.
///
/// Live metadata always wins; a thumbnail already resolved is kept, because the
/// worker only sends `Pending` for rows it has actually queued for fetching.
/// Rows belonging to *other* studies are never touched — that is what makes the
/// same merge serve both the initial cache-then-live sequence and the per-study
/// refresh (plan-43 §5).
fn merge_study_rows(state: &mut SeriesOverviewState, rows: Vec<SeriesPreviewRow>) {
    for row in rows {
        match state.index_of(&row.series_instance_uid) {
            Some(i) => {
                let keep_thumb = matches!(row.thumb, ThumbState::Pending)
                    && !state.rows[i].thumb.is_outstanding();
                let existing = std::mem::replace(&mut state.rows[i], row);
                if keep_thumb {
                    state.rows[i].thumb = existing.thumb;
                    state.rows[i].thumb_sop_uid = existing.thumb_sop_uid;
                }
            }
            None => state.rows.push(row),
        }
    }
}

/// Honour `prefer_registrations` once the rows include a REG series — unless
/// the user has already left the view the tab opened with, in which case
/// their choice stands and the preference is dropped.
fn apply_registration_preference(state: &mut SeriesOverviewState) {
    if !state.prefer_registrations {
        return;
    }
    if state.view.view != state.default_view {
        state.prefer_registrations = false;
        return;
    }
    if state.rows.iter().any(|r| is_spatial_reg(&r.modality)) {
        state.view.view = OverviewViewMode::Registrations;
        state.prefer_registrations = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ThumbImage;
    use std::sync::Arc;

    fn ready() -> ThumbState {
        ThumbState::Ready(Arc::new(ThumbImage {
            rgba: vec![0, 0, 0, 255],
            w: 1,
            h: 1,
        }))
    }

    fn row(series: &str, study: &str, thumb: ThumbState) -> SeriesPreviewRow {
        SeriesPreviewRow {
            series_instance_uid: series.to_owned(),
            study_instance_uid: study.to_owned(),
            study_description: String::new(),
            modality: "CT".to_owned(),
            series_number: String::new(),
            series_description: String::new(),
            series_date: String::new(),
            series_time: String::new(),
            study_date: String::new(),
            instance_count: Some(10),
            thumb_sop_uid: if matches!(thumb, ThumbState::Ready(_)) {
                "sop-1".to_owned()
            } else {
                String::new()
            },
            thumb,
        }
    }

    fn state_with(rows: Vec<SeriesPreviewRow>) -> SeriesOverviewState {
        let mut state = SeriesOverviewState::new(1);
        state.rows = rows;
        state
    }

    fn reg_row(series: &str) -> SeriesPreviewRow {
        let mut r = row(series, "ST1", ThumbState::Pending);
        r.modality = "REG".to_owned();
        r
    }

    #[test]
    fn a_first_run_with_a_reg_opens_in_the_registration_view() {
        let mut state = state_with(vec![row("S1", "ST1", ready())]);
        state.prefer_registrations = true;
        apply_registration_preference(&mut state);
        assert_eq!(state.view.view, OverviewViewMode::Grid);
        assert!(state.prefer_registrations, "still waiting for a REG row");

        state.rows.push(reg_row("R1"));
        apply_registration_preference(&mut state);
        assert_eq!(state.view.view, OverviewViewMode::Registrations);
        assert!(!state.prefer_registrations);
    }

    #[test]
    fn a_layout_the_user_picked_is_not_overridden() {
        let mut state = state_with(vec![reg_row("R1")]);
        state.prefer_registrations = true;
        state.view.view = OverviewViewMode::List;
        apply_registration_preference(&mut state);
        assert_eq!(state.view.view, OverviewViewMode::List);
        assert!(!state.prefer_registrations);
    }

    #[test]
    fn without_the_preference_a_reg_changes_nothing() {
        let mut state = state_with(vec![reg_row("R1")]);
        apply_registration_preference(&mut state);
        assert_eq!(state.view.view, OverviewViewMode::Grid);
    }

    #[test]
    fn a_partial_merge_leaves_other_studies_untouched() {
        // The regression test for plan-43 §7: a per-study refresh must not
        // disturb the studies it did not query. This is what breaks the moment
        // a partial run is allowed to send `SeriesOverviewQueryDone`, whose
        // `live_uids` would name only the refreshed study and drop the rest.
        let mut state = state_with(vec![
            row("R1", "S1", ready()),
            row("R2", "S2", ready()),
            row("R3", "S2", ready()),
        ]);

        merge_study_rows(&mut state, vec![row("R1", "S1", ThumbState::Pending)]);

        assert_eq!(state.rows.len(), 3, "no row may be dropped by a merge");
        for uid in ["R2", "R3"] {
            let i = state.index_of(uid).expect("other study's row survives");
            assert!(
                matches!(state.rows[i].thumb, ThumbState::Ready(_)),
                "{uid} must keep its resolved thumbnail"
            );
        }
    }

    #[test]
    fn a_resolved_thumbnail_survives_a_pending_merge() {
        // Live metadata wins, but the picture we already have is not thrown away
        // just because the worker did not re-queue it.
        let mut state = state_with(vec![row("R1", "S1", ready())]);
        let mut incoming = row("R1", "S1", ThumbState::Pending);
        incoming.series_description = "updated".to_owned();

        merge_study_rows(&mut state, vec![incoming]);

        assert_eq!(state.rows[0].series_description, "updated");
        assert!(matches!(state.rows[0].thumb, ThumbState::Ready(_)));
        assert_eq!(state.rows[0].thumb_sop_uid, "sop-1");
    }

    #[test]
    fn a_new_series_appends_rather_than_replacing() {
        // The case the whole plan exists for: a series arrived in a study
        // already on screen.
        let mut state = state_with(vec![row("R1", "S1", ready())]);
        merge_study_rows(
            &mut state,
            vec![
                row("R1", "S1", ThumbState::Pending),
                row("R_NEW", "S1", ThumbState::Pending),
            ],
        );

        assert_eq!(state.rows.len(), 2);
        assert!(matches!(
            state.rows[state.index_of("R1").unwrap()].thumb,
            ThumbState::Ready(_)
        ));
        assert!(matches!(
            state.rows[state.index_of("R_NEW").unwrap()].thumb,
            ThumbState::Pending
        ));
    }

    #[test]
    fn a_grown_series_gives_up_its_stale_thumbnail() {
        // The worker only sends `Pending` for rows it queued, and it queues a
        // series whose instance count moved — "the middle" of the stack has
        // shifted, so the cached picture is of the wrong slice. A `Loading` row
        // is outstanding, so the keep-thumb rule must not fire.
        let mut state = state_with(vec![row("R1", "S1", ThumbState::Loading)]);
        merge_study_rows(&mut state, vec![row("R1", "S1", ThumbState::Pending)]);
        assert!(matches!(state.rows[0].thumb, ThumbState::Pending));
    }
}
