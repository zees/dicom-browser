//! Lazy tree loading: a study's series, a series' instances, an instance's
//! references — each fetched the first time its node opens.

use std::sync::Arc;

use crate::backend::LoadState;
use crate::backend::references::RefsLoadState;

use super::super::DicomBrowserApp;
use super::super::tree_update::StudyKey;
use super::super::types::TaskResult;

impl DicomBrowserApp {
    pub(super) fn load_series(&mut self, pi: usize, si: usize, ctx: &egui::Context) {
        if self.browser_tabs[self.active_browser].patients[pi].studies[si].load_state
            == LoadState::Loading
        {
            return; // already in flight
        }
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        self.browser_tabs[self.active_browser].patients[pi].studies[si].load_state =
            LoadState::Loading;
        let uid = self.browser_tabs[self.active_browser].patients[pi].studies[si]
            .study_instance_uid
            .clone();
        let browser_id = self.browser_tabs[self.active_browser].id;
        let query_gen = self.browser_tabs[self.active_browser].query_generation;
        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        let study = StudyKey::of(&self.browser_tabs[self.active_browser].patients, pi, si);
        std::thread::spawn(move || {
            let tx_item = tx.clone();
            let ctx_item = ctx.clone();
            let result = backend.query_series_stream(&uid, &mut |series| {
                let _ = tx_item.send(TaskResult::SeriesStreamItem {
                    browser_id,
                    query_gen,
                    study: study.clone(),
                    series,
                });
                ctx_item.request_repaint();
            });
            let _ = tx.send(TaskResult::SeriesStreamDone {
                browser_id,
                query_gen,
                study,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub(super) fn load_instances(&mut self, pi: usize, si: usize, ri: usize, ctx: &egui::Context) {
        if self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri].load_state
            == LoadState::Loading
        {
            return; // already in flight
        }
        let Some(_backend) = self.browser_tabs[self.active_browser].backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri].load_state =
            LoadState::Loading;
        let study_uid = self.browser_tabs[self.active_browser].patients[pi].studies[si]
            .study_instance_uid
            .clone();
        let series_uid = self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri]
            .series_instance_uid
            .clone();
        let modality = self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri]
            .modality
            .clone();
        let browser_id = self.browser_tabs[self.active_browser].id;
        let query_gen = self.browser_tabs[self.active_browser].query_generation;
        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        let backend = Arc::clone(
            self.browser_tabs[self.active_browser]
                .backend
                .as_ref()
                .unwrap(),
        );
        let study = StudyKey::of(&self.browser_tabs[self.active_browser].patients, pi, si);
        std::thread::spawn(move || {
            let result = backend.query_instances(&study_uid, &series_uid, &modality);
            let _ = tx.send(TaskResult::InstancesLoaded {
                browser_id,
                query_gen,
                study,
                series_uid,
                search_gen: None,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub(super) fn load_references(
        &mut self,
        pi: usize,
        si: usize,
        ri: usize,
        ii: usize,
        ctx: &egui::Context,
    ) {
        let Some(backend) = self.browser_tabs[self.active_browser]
            .reference_backend
            .clone()
        else {
            return;
        };
        let sop_uid = self.browser_tabs[self.active_browser].patients[pi].studies[si].series[ri]
            .instances[ii]
            .sop_instance_uid
            .clone();
        // Skip if already loading or loaded.
        if let Some(cached) = self.browser_tabs[self.active_browser]
            .instance_refs
            .get(&sop_uid)
            && (cached.load_state == RefsLoadState::Loading
                || cached.load_state == RefsLoadState::Loaded)
        {
            return;
        }
        self.browser_tabs[self.active_browser]
            .instance_refs
            .entry(sop_uid.clone())
            .or_default()
            .load_state = RefsLoadState::Loading;
        let browser_id = self.browser_tabs[self.active_browser].id;
        let tx = self.task_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = backend
                .references_from(&sop_uid)
                .and_then(|from| backend.references_to(&sop_uid).map(|to| (from, to)));
            let _ = tx.send(TaskResult::ReferencesLoaded {
                browser_id,
                sop_uid,
                result,
            });
            ctx.request_repaint();
        });
    }
}
