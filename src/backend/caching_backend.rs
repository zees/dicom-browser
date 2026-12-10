//! A [`DicomBackend`] decorator that serves retrievals from the local
//! instance cache and files what the archive delivers (plan-50 §4.3).
//!
//! Installed by [`build_recording_backend`](super::recording_backend::build_recording_backend)
//! **inside** the recorder — `RecordingBackend(CachingBackend(raw))` — so a
//! cached instance is still recorded and a workspace export still sees
//! everything the session loaded. A connection that is not cached gets no
//! decorator at all, so the default costs nothing.
//!
//! Two rules keep it safe:
//!
//! - **Only complete objects are written.** Anything retrieved with a
//!   `stop_tag` is passed through and never stored, on any backend: a header
//!   must never later be handed out as the object. A complete cached object
//!   does answer a header request, parsed up to the stop tag.
//! - **The cache never makes a retrieval fail.** A file that does not parse is
//!   dropped and fetched from the archive; a series whose instance list cannot
//!   be queried is delegated as it would be without the cache.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;
use log::{debug, info, warn};

use super::{
    BackendError, CMovePushCapable, DicomBackend, Instance, InstanceRef, OnBatchResult, Patient,
    QueryCancel, RetrieveOutcome, SendRsCapable, Series, StoreItem, StoreOutcome, StoreShardError,
    StudyQuery, StudyQueryObserver, TransferMeter, run_batch_with,
};
use crate::dicomhelper::raw_bytes::{RawInstance, RawOrigin};
use crate::instance_cache::{CachedEntry, EntryMeta, InstanceCache};
use dicom_dictionary_std::tags;

/// How many cached files are parsed at once when a batch has several hits.
const HIT_POOL: usize = 4;

/// Wraps a remote backend with the local instance cache.
pub struct CachingBackend {
    inner: Arc<dyn DicomBackend>,
    cache: InstanceCache,
    archive_key: String,
}

impl CachingBackend {
    pub fn new(inner: Arc<dyn DicomBackend>, cache: InstanceCache, archive_key: String) -> Self {
        Self {
            inner,
            cache,
            archive_key,
        }
    }

    fn lookup_items(&self, items: &[InstanceRef]) -> HashMap<String, CachedEntry> {
        let sops: Vec<&str> = items.iter().map(|i| i.sop_uid.as_str()).collect();
        self.cache.lookup_many(&self.archive_key, &sops)
    }

    /// Mark the series of these entries as just used.
    fn note_access<'a>(&self, entries: impl IntoIterator<Item = &'a CachedEntry>) {
        let series: HashSet<&str> = entries.into_iter().map(|e| e.series_uid.as_str()).collect();
        self.cache.note_access(&self.archive_key, series);
    }

    /// Parse the cached hits among `items` on a small local pool, delivering
    /// each through `on_object(index into items, object)`. Returns the indices
    /// whose cached file did not parse — they were dropped from the cache and
    /// must be fetched from the archive.
    fn serve_hits(
        &self,
        items: &[InstanceRef],
        hits: &HashMap<String, CachedEntry>,
        stop_tag: Option<Tag>,
        on_object: &mut dyn FnMut(usize, DefaultDicomObject),
    ) -> Vec<usize> {
        let hit_idx: Vec<usize> = (0..items.len())
            .filter(|&i| hits.contains_key(&items[i].sop_uid))
            .collect();
        if hit_idx.is_empty() {
            return Vec::new();
        }
        let hit_items: Vec<InstanceRef> = hit_idx.iter().map(|&i| items[i].clone()).collect();
        let mut failed = Vec::new();
        run_batch_with(
            &hit_items,
            HIT_POOL,
            |item| {
                let entry = &hits[&item.sop_uid];
                self.cache
                    .open_object(&self.archive_key, &item.sop_uid, entry, stop_tag)
                    .ok_or_else(|| BackendError("cached file unreadable".to_owned()))
            },
            &mut |sub, _, result| match result {
                Ok(obj) => on_object(hit_idx[sub], obj),
                Err(_) => failed.push(hit_idx[sub]),
            },
        );
        self.note_access(hits.values());
        failed
    }

    /// The batch path shared by the plain and the metered variant: hits first
    /// from disk, then every miss to the inner backend as **one** batch, so it
    /// keeps its parallelism and its series-level moves. Outcome indices are
    /// always in the caller's numbering.
    fn get_objects(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<Tag>,
        meter: Option<&TransferMeter>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        let hits = self.lookup_items(items);
        let mut misses: Vec<usize> = (0..items.len())
            .filter(|&i| !hits.contains_key(&items[i].sop_uid))
            .collect();
        let failed = self.serve_hits(items, &hits, stop_tag, &mut |index, obj| {
            // Local reads feed no bytes, but still count as finished so the
            // progress bar advances per delivered instance.
            if let Some(m) = meter {
                drop(m.start());
            }
            on_instance(RetrieveOutcome {
                item: &items[index],
                index,
                object: Ok(obj),
            });
        });
        misses.extend(failed);
        if !hits.is_empty() {
            debug!(
                "[instance_cache] batch of {}: {} from cache",
                items.len(),
                items.len() - misses.len()
            );
        }
        if misses.is_empty() {
            return Ok(());
        }
        misses.sort_unstable();

        // No hits at all: hand the caller's own slice through, no remapping.
        let all_missed = misses.len() == items.len();
        let sub: Vec<InstanceRef> = if all_missed {
            Vec::new()
        } else {
            misses.iter().map(|&i| items[i].clone()).collect()
        };
        let batch: &[InstanceRef] = if all_missed { items } else { &sub };
        let mut forward = |out: RetrieveOutcome| {
            let index = if all_missed {
                out.index
            } else {
                misses[out.index]
            };
            if stop_tag.is_none()
                && let Ok(obj) = &out.object
            {
                self.cache
                    .store_object(&self.archive_key, meta_of(&items[index]), obj);
            }
            on_instance(RetrieveOutcome {
                item: &items[index],
                index,
                object: out.object,
            });
        };
        match meter {
            Some(m) => self
                .inner
                .get_instance_objects_metered(batch, stop_tag, m, &mut forward),
            None => self
                .inner
                .get_instance_objects(batch, stop_tag, &mut forward),
        }
    }

    /// The inner series call, writing each arrival through and skipping SOP
    /// UIDs already delivered from the cache.
    fn delegate_series(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_total: &mut dyn FnMut(usize),
        delivered: &HashSet<String>,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        self.inner
            .get_series_objects_with_total(study_uid, series_uid, on_total, &mut |obj| {
                let sop = sop_uid_of(&obj);
                if !sop.is_empty() && delivered.contains(&sop) {
                    return; // already served from the cache
                }
                self.cache.store_object(
                    &self.archive_key,
                    EntryMeta::new(study_uid, series_uid, &sop, ""),
                    &obj,
                );
                on_instance(obj);
            })
    }
}

fn meta_of(item: &InstanceRef) -> EntryMeta {
    EntryMeta::new(
        &item.study_uid,
        &item.series_uid,
        &item.sop_uid,
        &item.sop_class_uid,
    )
}

fn sop_uid_of(obj: &DefaultDicomObject) -> String {
    obj.element_opt(tags::SOP_INSTANCE_UID)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim_end_matches(['\0', ' ']).trim().to_owned())
        .unwrap_or_default()
}

// Every method not about retrieval delegates verbatim. Keeping the
// pass-throughs explicit (rather than relying on the trait defaults) means a
// decorated backend behaves exactly like the one it wraps — the defaults are
// serial and would strip the inner backend's parallelism and its series-level
// C-MOVE.
impl DicomBackend for CachingBackend {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn shutdown(&self) -> Result<(), BackendError> {
        self.inner.shutdown()
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        self.inner.query_studies(query)
    }

    fn query_studies_with_progress(
        &self,
        query: &StudyQuery,
        on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        self.inner.query_studies_with_progress(query, on_progress)
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
    ) -> Result<Vec<Patient>, BackendError> {
        self.inner
            .query_studies_cancellable(query, cancel, observer)
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        self.inner.query_series(study_instance_uid)
    }

    fn query_series_stream(
        &self,
        study_instance_uid: &str,
        on_series: &mut dyn FnMut(Series),
    ) -> Result<(), BackendError> {
        self.inner
            .query_series_stream(study_instance_uid, on_series)
    }

    fn query_instances(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        self.inner
            .query_instances(study_instance_uid, series_instance_uid, modality)
    }

    fn query_instances_with_keys(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
        keys: &dicom_object::InMemDicomObject,
    ) -> Result<Option<Vec<(Instance, dicom_object::InMemDicomObject)>>, BackendError> {
        self.inner.query_instances_with_keys(
            study_instance_uid,
            series_instance_uid,
            modality,
            keys,
        )
    }

    /// A hit hands out the cached file itself — a backend-owned path, not a
    /// scratch copy, so callers leave it alone. A miss caches a copy of the
    /// archive's scratch file and returns the scratch path as before.
    fn get_instance(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        if let Some(entry) = self.cache.lookup(&self.archive_key, sop_instance_uid) {
            self.note_access([&entry]);
            return Ok(entry.path);
        }
        let path = self.inner.get_instance(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        self.cache.store_file(
            &self.archive_key,
            EntryMeta::new(
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
                sop_class_uid,
            ),
            &path,
        );
        Ok(path)
    }

    fn get_instance_object(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        if let Some(entry) = self.cache.lookup(&self.archive_key, sop_instance_uid)
            && let Some(obj) =
                self.cache
                    .open_object(&self.archive_key, sop_instance_uid, &entry, None)
        {
            self.note_access([&entry]);
            return Ok(obj);
        }
        let obj = self.inner.get_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        self.cache.store_object(
            &self.archive_key,
            EntryMeta::new(
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
                sop_class_uid,
            ),
            &obj,
        );
        Ok(obj)
    }

    /// A hit hands out the blob (mapped by the viewer once needed) with
    /// whether it holds the bytes as received. A miss stores the bytes the
    /// archive delivered as they are (plan-74) — or, without bytes (DICOM
    /// JSON), the object re-encoded as before — and returns them unchanged.
    fn get_instance_object_raw(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<(DefaultDicomObject, Option<RawInstance>), BackendError> {
        if let Some(entry) = self.cache.lookup(&self.archive_key, sop_instance_uid)
            && let Some(obj) =
                self.cache
                    .open_object(&self.archive_key, sop_instance_uid, &entry, None)
        {
            self.note_access([&entry]);
            let raw = RawInstance::file(
                entry.path,
                RawOrigin::Cached {
                    as_received: entry.as_received,
                },
                obj.meta().transfer_syntax(),
            );
            return Ok((obj, Some(raw)));
        }
        let (obj, raw) = self.inner.get_instance_object_raw(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        let meta = EntryMeta::new(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        );
        match raw.as_ref().and_then(RawInstance::full_bytes) {
            Some(bytes) => self
                .cache
                .store_bytes(&self.archive_key, meta, &obj, bytes.clone()),
            None => self.cache.store_object(&self.archive_key, meta, &obj),
        }
        Ok((obj, raw))
    }

    /// Served from a complete cached object when there is one; otherwise
    /// delegated and **never written** — the result may be a header only.
    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
        stop_tag: Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        if let Some(entry) = self.cache.lookup(&self.archive_key, sop_instance_uid)
            && let Some(obj) =
                self.cache
                    .open_object(&self.archive_key, sop_instance_uid, &entry, Some(stop_tag))
        {
            self.note_access([&entry]);
            return Ok(obj);
        }
        self.inner.get_instance_object_until(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
            stop_tag,
        )
    }

    fn get_instance_objects(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.get_objects(items, stop_tag, None, on_instance)
    }

    fn get_instance_objects_metered(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<Tag>,
        meter: &TransferMeter,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.get_objects(items, stop_tag, Some(meter), on_instance)
    }

    fn get_instance_files(&self, items: &[InstanceRef], on_file: &mut OnBatchResult<'_, PathBuf>) {
        let hits = self.lookup_items(items);
        let mut misses = Vec::new();
        for (index, item) in items.iter().enumerate() {
            match hits.get(&item.sop_uid) {
                Some(entry) => on_file(index, item, Ok(entry.path.clone())),
                None => misses.push(index),
            }
        }
        self.note_access(hits.values());
        if misses.is_empty() {
            return;
        }
        let sub: Vec<InstanceRef> = misses.iter().map(|&i| items[i].clone()).collect();
        self.inner
            .get_instance_files(&sub, &mut |sub_index, _, result| {
                let index = misses[sub_index];
                if let Ok(path) = &result {
                    self.cache
                        .store_file(&self.archive_key, meta_of(&items[index]), path);
                }
                on_file(index, &items[index], result);
            });
    }

    /// The series path (plan-50 §4.3). A live instance query decides what
    /// exists; the cache only answers what an instance contains.
    fn get_series_objects_with_total(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let none = HashSet::new();
        let instances =
            match self
                .inner
                .query_instances(study_instance_uid, series_instance_uid, "")
            {
                Ok(list) if !list.is_empty() => list,
                // No instance list (an archive without IMAGE-level C-FIND), or an
                // empty one: the cache must never make a series fail that loaded
                // before, so delegate as-is, still writing through.
                Ok(_) => {
                    return self.delegate_series(
                        study_instance_uid,
                        series_instance_uid,
                        on_total,
                        &none,
                        on_instance,
                    );
                }
                Err(e) => {
                    warn!(
                        "[instance_cache] instance query for series {series_instance_uid} failed \
                     ({e}); retrieving without the cache"
                    );
                    return self.delegate_series(
                        study_instance_uid,
                        series_instance_uid,
                        on_total,
                        &none,
                        on_instance,
                    );
                }
            };
        let items: Vec<InstanceRef> = instances
            .iter()
            .map(|inst| {
                InstanceRef::new(
                    study_instance_uid,
                    series_instance_uid,
                    &inst.sop_instance_uid,
                    &inst.sop_class_uid,
                )
            })
            .collect();
        let hits = self.lookup_items(&items);
        if hits.is_empty() {
            return self.delegate_series(
                study_instance_uid,
                series_instance_uid,
                on_total,
                &none,
                on_instance,
            );
        }

        on_total(items.len());
        let mut delivered: HashSet<String> = HashSet::new();
        let mut received = 0usize;
        let failed = self.serve_hits(&items, &hits, None, &mut |index, obj| {
            delivered.insert(items[index].sop_uid.clone());
            received += 1;
            on_instance(obj);
        });
        let mut misses: Vec<usize> = (0..items.len())
            .filter(|&i| !hits.contains_key(&items[i].sop_uid))
            .collect();
        misses.extend(failed);
        info!(
            "[instance_cache] series {series_instance_uid}: {} of {} instance(s) from cache",
            received,
            items.len()
        );
        if misses.is_empty() {
            return Ok(());
        }

        // Moving the whole series is one request on a C-MOVE series-mode
        // archive; per-instance moves of most of it would be many. Already
        // delivered arrivals are dropped so no slice arrives twice.
        if self.inner.prefers_series_batches() && misses.len() * 2 > items.len() {
            let mut got_more = false;
            let result = self.delegate_series(
                study_instance_uid,
                series_instance_uid,
                &mut |_| {},
                &delivered,
                &mut |obj| {
                    got_more = true;
                    on_instance(obj);
                },
            );
            return match result {
                Err(e) if received == 0 && !got_more => Err(e),
                Err(e) => {
                    warn!("[instance_cache] rest of series {series_instance_uid}: {e}");
                    Ok(())
                }
                Ok(()) => Ok(()),
            };
        }

        misses.sort_unstable();
        let sub: Vec<InstanceRef> = misses.iter().map(|&i| items[i].clone()).collect();
        let mut first_error: Option<BackendError> = None;
        self.get_objects(&sub, None, None, &mut |out| match out.object {
            Ok(obj) => {
                received += 1;
                on_instance(obj);
            }
            Err(e) => {
                warn!(
                    "get_series_objects: instance {} unavailable: {e}",
                    out.item.sop_uid
                );
                first_error.get_or_insert(e);
            }
        })?;
        match first_error {
            Some(e) if received == 0 => Err(e),
            _ => Ok(()),
        }
    }

    fn prefers_series_batches(&self) -> bool {
        self.inner.prefers_series_batches()
    }

    fn retrieve_parallelism(&self) -> usize {
        self.inner.retrieve_parallelism()
    }

    fn stop_tag_bounds_transfer(&self) -> bool {
        self.inner.stop_tag_bounds_transfer()
    }

    fn local_series_paths(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
    ) -> Option<Vec<(String, PathBuf)>> {
        self.inner
            .local_series_paths(study_instance_uid, series_instance_uid)
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        self.inner.store_instance(file_path)
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        self.inner.store_instance_object(obj)
    }

    fn store_shard(
        &self,
        sop_class_uid: &str,
        proposed_ts: &[String],
        items: &mut dyn Iterator<Item = StoreItem>,
        on_result: &mut dyn FnMut(StoreOutcome),
    ) -> Result<(), StoreShardError> {
        self.inner
            .store_shard(sop_class_uid, proposed_ts, items, on_result)
    }

    fn store_parallelism(&self) -> usize {
        self.inner.store_parallelism()
    }

    fn store_chunk_size(&self) -> usize {
        self.inner.store_chunk_size()
    }

    fn as_send_rs_capable(&self) -> Option<&dyn SendRsCapable> {
        self.inner.as_send_rs_capable()
    }

    fn as_cmove_push_capable(&self) -> Option<&dyn CMovePushCapable> {
        self.inner.as_cmove_push_capable()
    }

    fn fhir_imaging_study(&self, study_instance_uid: &str) -> Option<serde_json::Value> {
        self.inner.fhir_imaging_study(study_instance_uid)
    }

    // A raw query is never recorded or cached (plan-83 D6): straight through.
    fn raw_find(
        &self,
        req: &crate::backend::RawFindRequest,
        cancel: &crate::backend::QueryCancel,
        on_event: &mut dyn FnMut(crate::backend::FindEvent),
    ) -> Result<(), BackendError> {
        self.inner.raw_find(req, cancel, on_event)
    }
}

#[cfg(test)]
mod tests;
