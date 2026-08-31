//! Task results for the Series Overview tab.
//!
//! Every handler drops results whose `generation` no longer matches the tab's:
//! re-opening the overview for another patient bumps it, so a slow thumbnail
//! from the previous scope cannot land in the new one. The `browser_id` check
//! does the same across browser tabs.

use std::collections::HashSet;

use crate::model::{
    SeriesOverviewPhase, SeriesOverviewState, SeriesPreviewRow, ThumbState, sort_newest_first,
};

use crate::backend::{LoadState, Series};

use super::super::DicomBrowserApp;

impl DicomBrowserApp {
    /// The tab's overview state, but only if this result is still current.
    fn series_overview_for(
        &mut self,
        browser_id: u64,
        generation: u64,
    ) -> Option<&mut SeriesOverviewState> {
        let bi = self.browser_idx_by_id(browser_id)?;
        self.browser_tabs[bi]
            .series_overview_state
            .as_mut()
            .filter(|s| s.generation == generation)
    }

    pub(super) fn on_series_overview_rows(
        &mut self,
        browser_id: u64,
        generation: u64,
        replace: bool,
        rows: Vec<SeriesPreviewRow>,
        study_uid: String,
        tree_series: Vec<Series>,
    ) {
        if !tree_series.is_empty() {
            self.fill_tree_series(browser_id, &study_uid, tree_series);
        }
        let Some(state) = self.series_overview_for(browser_id, generation) else {
            return;
        };
        if replace {
            state.rows = rows;
        } else {
            // Merge one study's live rows in by UID. Live metadata always wins;
            // a thumbnail already resolved from the cache is kept, because the
            // worker only sends `Pending` for rows it has queued for fetching.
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
        sort_newest_first(&mut state.rows);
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
        if tab.patients[pi].studies[si].load_state != LoadState::NotLoaded {
            return;
        }
        tab.tree_state.series_open[pi][si] = vec![false; series.len()];
        tab.patients[pi].studies[si].series = series;
        tab.patients[pi].studies[si].load_state = LoadState::Loaded;
    }

    pub(super) fn on_series_overview_query_done(
        &mut self,
        browser_id: u64,
        generation: u64,
        live_uids: Vec<String>,
        error: Option<String>,
    ) {
        let Some(state) = self.series_overview_for(browser_id, generation) else {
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
    }

    pub(super) fn on_series_overview_thumb(
        &mut self,
        browser_id: u64,
        generation: u64,
        series_uid: String,
        thumb: ThumbState,
        sop_uid: Option<String>,
    ) {
        let Some(state) = self.series_overview_for(browser_id, generation) else {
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
        browser_id: u64,
        generation: u64,
        pool_id: u64,
    ) {
        let Some(bi) = self.browser_idx_by_id(browser_id) else {
            return;
        };
        // A pool the user stopped can finish draining *after* Resume started
        // its replacement. Only the pool the tab is actually waiting on may
        // clear the queue handle, or the new pool would look stopped.
        if self.browser_tabs[bi].series_overview_pool_id != pool_id {
            return;
        }
        let stale = self.browser_tabs[bi]
            .series_overview_state
            .as_ref()
            .is_none_or(|s| s.generation != generation);
        self.browser_tabs[bi].series_overview_queue = None;
        if stale {
            return;
        }
        if let Some(state) = self.browser_tabs[bi].series_overview_state.as_mut() {
            // Anything still marked outstanding was cut short by a Stop.
            for row in &mut state.rows {
                if row.thumb.is_outstanding() {
                    row.thumb = ThumbState::Pending;
                }
            }
            state.phase = SeriesOverviewPhase::Ready;
        }
    }
}
