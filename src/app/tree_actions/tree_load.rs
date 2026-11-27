//! Lazy tree loading: a study's series, a series' instances, an instance's
//! references — each fetched the first time its node opens.

use crate::app::spawn::{spawn_stream, spawn_task};
use std::sync::Arc;

use crate::backend::LoadState;
use crate::backend::references::RefsLoadState;

use super::super::DicomBrowserApp;
use super::super::tree_update::StudyKey;
use super::super::types::TaskResult;

impl DicomBrowserApp {
    pub(super) fn load_series(&mut self, pi: usize, si: usize) {
        let Some(study) = self.browser().study(pi, si) else {
            self.tree_node_gone();
            return;
        };
        if study.load_state == LoadState::Loading {
            return; // already in flight
        }
        let uid = study.study_instance_uid.clone();
        let Some(_backend) = self.browser().backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        if let Some(study) = self.browser_mut().study_mut(pi, si) {
            study.load_state = LoadState::Loading;
        }
        let browser_id = self.browser().id;
        let query_gen = self.browser().query_generation;
        let backend = Arc::clone(self.browser().backend.as_ref().unwrap());
        // Validated at the top of this call.
        let Some(study) = StudyKey::of(&self.browser().patients, pi, si) else {
            return;
        };
        self.spawn_series_stream(backend, uid, browser_id, query_gen, study);
    }

    /// Stream `study_uid`'s series into the tree as `SeriesStreamItem`s, then
    /// `SeriesStreamDone`. Shared by expanding a study, a search and a
    /// navigation that opens one.
    pub(in crate::app) fn spawn_series_stream(
        &self,
        backend: Arc<dyn crate::backend::DicomBackend>,
        study_uid: String,
        browser_id: u64,
        query_gen: u64,
        study: StudyKey,
    ) {
        spawn_stream("series-stream", self.worker(), move |w| {
            let result = backend.query_series_stream(&study_uid, &mut |series| {
                w.send(TaskResult::SeriesStreamItem {
                    browser_id,
                    query_gen,
                    study: study.clone(),
                    series,
                });
            });
            w.send(TaskResult::SeriesStreamDone {
                browser_id,
                query_gen,
                study,
                result,
            });
        });
    }

    pub(super) fn load_instances(&mut self, pi: usize, si: usize, ri: usize) {
        let (Some(study), Some(series)) = (
            self.browser().study(pi, si),
            self.browser().series(pi, si, ri),
        ) else {
            self.tree_node_gone();
            return;
        };
        if series.load_state == LoadState::Loading {
            return; // already in flight
        }
        let study_uid = study.study_instance_uid.clone();
        let series_uid = series.series_instance_uid.clone();
        let modality = series.modality.clone();
        let Some(_backend) = self.browser().backend.as_ref() else {
            self.status = "No active backend".to_owned();
            return;
        };
        if let Some(series) = self.browser_mut().series_mut(pi, si, ri) {
            series.load_state = LoadState::Loading;
        }
        let browser_id = self.browser().id;
        let query_gen = self.browser().query_generation;
        let backend = Arc::clone(self.browser().backend.as_ref().unwrap());
        // Validated at the top of this call.
        let Some(study) = StudyKey::of(&self.browser().patients, pi, si) else {
            return;
        };
        spawn_task("instances-query", self.worker(), move || {
            let result = backend.query_instances(&study_uid, &series_uid, &modality);
            TaskResult::InstancesLoaded {
                browser_id,
                query_gen,
                study,
                series_uid,
                search_gen: None,
                result,
            }
        });
    }

    pub(super) fn load_references(&mut self, pi: usize, si: usize, ri: usize, ii: usize) {
        let Some(backend) = self.browser().reference_backend.clone() else {
            return;
        };
        let Some(instance) = self.browser().instance(pi, si, ri, ii) else {
            self.tree_node_gone();
            return;
        };
        let sop_uid = instance.sop_instance_uid.clone();
        // Skip if already loading or loaded.
        if let Some(cached) = self.browser().instance_refs.get(&sop_uid)
            && (cached.load_state == RefsLoadState::Loading
                || cached.load_state == RefsLoadState::Loaded)
        {
            return;
        }
        self.browser_mut()
            .instance_refs
            .entry(sop_uid.clone())
            .or_default()
            .load_state = RefsLoadState::Loading;
        let browser_id = self.browser().id;
        spawn_task("references-load", self.worker(), move || {
            let result = backend
                .references_from(&sop_uid)
                .and_then(|from| backend.references_to(&sop_uid).map(|to| (from, to)));
            TaskResult::ReferencesLoaded {
                browser_id,
                sop_uid,
                result,
            }
        });
    }
}
