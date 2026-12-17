//! A [`DicomBackend`] decorator that records which SOP instances a session
//! actually fetched.
//!
//! Viewer state alone is not a complete file manifest: `slice_sop_uids` lacks
//! study/series/class, SEG and KOS tabs never record their source series, REG's
//! secondary series and KOS alt-bases are dropped after loading. Re-deriving
//! that per modality would duplicate every reference parser in the app.
//!
//! Instead, every browser tab's backend is wrapped in a [`RecordingBackend`] at
//! connect time. It delegates every trait method verbatim and, on the four
//! retrieval paths, files the instance into a shared [`InstanceRecord`]. What
//! comes out is exactly what the session loaded — follow-up workers included —
//! with no worker changes. `src/app/workspace_export.rs` turns that set into the
//! `data/` half of a `.dwz` bundle.
//!
//! Sitting in front of every tab's retrievals also makes it the place that
//! counts them as foreground activity on the archive
//! ([`ArchiveActivity`](super::activity::ArchiveActivity)), which background
//! work yields to.
//!
//! Each record also carries the instance's patient demographics, so a
//! patient-scoped export can filter the set with the same `(id, name)` identity
//! the Viewer's patient tabs group by.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dicom_core::Tag;
use dicom_object::DefaultDicomObject;

use super::activity::{ArchiveActivity, ForegroundGuard, is_background_thread};
use super::delete::DeleteCapable;
use super::references::ReferenceQueryable;
use super::{
    BackendError, CMovePushCapable, DicomBackend, Instance, InstanceRef, Patient, QueryCancel,
    RetrieveOutcome, SendRsCapable, Series, StoreItem, StoreOutcome, StoreShardError, StudyQuery,
    StudyQueryObserver,
};
use crate::dicomhelper::read::prim_str;
use dicom_dictionary_std::tags;

/// Stop reading just past Patient Sex — enough for the whole patient identity,
/// cheap enough to run on every instance retrieved as a bare file path.
const PATIENT_STOP_TAG: Tag = tags::GENDER_IDENTITY_SEQUENCE;

/// The four patient attributes that identify an instance's patient.
///
/// The single reader for these attributes: `app::types::PatientTag` is built
/// from this, so an export's patient scope and the Viewer's patient tabs can
/// never disagree about who an object belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatientAttrs {
    pub id: String,
    pub name: String,
    /// Raw DICOM date string (YYYYMMDD).
    pub birth_date: String,
    pub sex: String,
}

impl PatientAttrs {
    /// Read the patient module off a parsed instance. Missing or unreadable
    /// attributes degrade to empty strings.
    pub fn from_object(obj: &DefaultDicomObject) -> Self {
        Self {
            id: prim_str(obj, tags::PATIENT_ID),
            name: prim_str(obj, tags::PATIENT_NAME),
            birth_date: prim_str(obj, tags::PATIENT_BIRTH_DATE),
            sex: prim_str(obj, tags::PATIENT_SEX),
        }
    }

    /// Read the patient module off a local Part-10 file, header only (it
    /// stops just past Patient Sex), so it is cheap enough to run on every
    /// instance retrieved as a bare file path.
    pub fn from_file(path: &std::path::Path) -> Result<Self, String> {
        crate::dicomhelper::open::open_lenient_until(path, PATIENT_STOP_TAG)
            .map(|obj| Self::from_object(&obj))
    }

    /// Grouping identity: PatientID + PatientName, both trimmed.
    pub fn key(&self) -> (&str, &str) {
        (self.id.trim(), self.name.trim())
    }
}

/// One instance the session fetched, with everything needed to fetch it again.
#[derive(Clone, Debug)]
pub struct RecordedInstance {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
    /// `None` when the patient could not be read (a path-only retrieval whose
    /// header re-parse failed). Such an entry is kept by a whole-session export
    /// and dropped by a patient-scoped one.
    pub patient: Option<PatientAttrs>,
}

/// The shared, de-duplicated set of instances fetched through one backend.
///
/// Keyed by SOP Instance UID: the same instance fetched twice (once for the
/// volume, once by a follow-up worker) is one bundle entry.
#[derive(Default)]
pub struct InstanceRecord {
    entries: Mutex<BTreeMap<String, RecordedInstance>>,
}

impl InstanceRecord {
    /// File one instance. A later record for the same SOP UID refines the
    /// earlier one: non-empty fields win, so a path-only fetch that could not
    /// read the patient is upgraded when the object is later parsed.
    pub fn record(&self, entry: RecordedInstance) {
        if entry.sop_uid.trim().is_empty() {
            return;
        }
        let mut guard = match self.entries.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        match guard.get_mut(&entry.sop_uid) {
            Some(existing) => {
                if existing.study_uid.is_empty() {
                    existing.study_uid = entry.study_uid;
                }
                if existing.series_uid.is_empty() {
                    existing.series_uid = entry.series_uid;
                }
                if existing.sop_class_uid.is_empty() {
                    existing.sop_class_uid = entry.sop_class_uid;
                }
                if existing.patient.is_none() {
                    existing.patient = entry.patient;
                }
            }
            None => {
                guard.insert(entry.sop_uid.clone(), entry);
            }
        }
    }

    /// A copy of everything recorded so far, in SOP-UID order.
    pub fn snapshot(&self) -> Vec<RecordedInstance> {
        match self.entries.lock() {
            Ok(g) => g.values().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().values().cloned().collect(),
        }
    }
}

/// Wraps a backend and records every instance retrieved through it.
pub struct RecordingBackend {
    inner: Arc<dyn DicomBackend>,
    record: Arc<InstanceRecord>,
    /// The archive's foreground counter: every retrieve through here counts,
    /// unless its thread runs background work. `None` counts nothing.
    activity: Option<Arc<ArchiveActivity>>,
}

impl RecordingBackend {
    pub fn new(inner: Arc<dyn DicomBackend>, record: Arc<InstanceRecord>) -> Self {
        Self {
            inner,
            record,
            activity: None,
        }
    }

    /// Count this retrieve as foreground activity on the archive, unless the
    /// calling thread runs background work.
    fn foreground(&self) -> Option<ForegroundGuard> {
        self.activity
            .as_ref()
            .filter(|_| !is_background_thread())
            .map(ArchiveActivity::begin)
    }

    /// Wrap `inner` unless it is already a recording backend, returning the
    /// backend to install and the record set to read the manifest from.
    /// `activity` is the archive's foreground counter
    /// ([`ArchiveActivity::for_archive`]).
    pub fn wrap(
        inner: Arc<dyn DicomBackend>,
        activity: Option<Arc<ArchiveActivity>>,
    ) -> (Arc<dyn DicomBackend>, Arc<InstanceRecord>) {
        let record = Arc::new(InstanceRecord::default());
        let wrapped = Arc::new(Self {
            activity,
            ..Self::new(inner, Arc::clone(&record))
        }) as Arc<dyn DicomBackend>;
        (wrapped, record)
    }

    /// Record a batch outcome's object, if it has one.
    fn record_outcome(&self, out: &RetrieveOutcome) {
        if let Ok(obj) = &out.object {
            self.record_object(
                &out.item.study_uid,
                &out.item.series_uid,
                &out.item.sop_uid,
                &out.item.sop_class_uid,
                obj,
            );
        }
    }

    /// Record an instance we hold the parsed object for: every field comes off
    /// the object, with the call's UIDs as a fallback for a lenient parse.
    fn record_object(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        sop_class_uid: &str,
        obj: &DefaultDicomObject,
    ) {
        let from_obj = |tag, fallback: &str| {
            let v = prim_str(obj, tag);
            if v.is_empty() { fallback.to_owned() } else { v }
        };
        self.record.record(RecordedInstance {
            study_uid: from_obj(tags::STUDY_INSTANCE_UID, study_uid),
            series_uid: from_obj(tags::SERIES_INSTANCE_UID, series_uid),
            sop_uid: from_obj(tags::SOP_INSTANCE_UID, sop_uid),
            sop_class_uid: from_obj(tags::SOP_CLASS_UID, sop_class_uid),
            patient: Some(PatientAttrs::from_object(obj)),
        });
    }

    /// Record an instance we only hold a file path for. The file is local by
    /// then (a real path for the filesystem backend, a temp file for the
    /// others), so re-opening it header-only to read the patient is cheap; a
    /// failure degrades to "unknown patient" rather than losing the entry.
    fn record_path(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        sop_class_uid: &str,
        path: &std::path::Path,
    ) {
        let patient = match PatientAttrs::from_file(path) {
            Ok(patient) => Some(patient),
            Err(e) => {
                log::warn!(
                    "[RECORD] patient unknown for {sop_uid} ({}): {e}",
                    path.display()
                );
                None
            }
        };
        self.record.record(RecordedInstance {
            study_uid: study_uid.to_owned(),
            series_uid: series_uid.to_owned(),
            sop_uid: sop_uid.to_owned(),
            sop_class_uid: sop_class_uid.to_owned(),
            patient,
        });
    }
}

// Every method delegates; only the four retrieval paths also record. Keeping
// the pass-throughs explicit (rather than relying on the trait defaults) means
// a decorated backend behaves exactly like the one it wraps.
impl DicomBackend for RecordingBackend {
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

    fn get_instance(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        let _foreground = self.foreground();
        let path = self.inner.get_instance(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        self.record_path(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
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
        let _foreground = self.foreground();
        let obj = self.inner.get_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        self.record_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
            &obj,
        );
        Ok(obj)
    }

    /// Forwarded like the object call: the default would drop the bytes.
    fn get_instance_object_raw(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<
        (
            DefaultDicomObject,
            Option<crate::dicomhelper::raw_bytes::RawInstance>,
        ),
        BackendError,
    > {
        let _foreground = self.foreground();
        let (obj, raw) = self.inner.get_instance_object_raw(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        self.record_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
            &obj,
        );
        Ok((obj, raw))
    }

    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
        stop_tag: Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        let _foreground = self.foreground();
        let obj = self.inner.get_instance_object_until(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
            stop_tag,
        )?;
        // A bounded read may stop before the patient module is even reached, so
        // the identifying UIDs are taken from the call, not the partial object.
        self.record.record(RecordedInstance {
            study_uid: study_instance_uid.to_owned(),
            series_uid: series_instance_uid.to_owned(),
            sop_uid: sop_instance_uid.to_owned(),
            sop_class_uid: sop_class_uid.to_owned(),
            patient: (stop_tag > tags::PATIENT_SEX).then(|| PatientAttrs::from_object(&obj)),
        });
        Ok(obj)
    }

    fn get_series_objects_with_total(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let _foreground = self.foreground();
        self.inner.get_series_objects_with_total(
            study_instance_uid,
            series_instance_uid,
            on_total,
            &mut |obj| {
                self.record_object(study_instance_uid, series_instance_uid, "", "", &obj);
                on_instance(obj);
            },
        )
    }

    // All of the following MUST forward. The trait defaults are serial or
    // per-instance and would silently strip the wrapped backend's parallelism
    // and its series-level C-MOVE — and this wrapper
    // sits in front of every browser tab's backend, so falling through to them
    // would make `retrieve_mode` ineffective for exactly the paths plan-32 set
    // out to fix.
    fn get_instance_objects(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        let _foreground = self.foreground();
        self.inner
            .get_instance_objects(items, stop_tag, &mut |out| {
                self.record_outcome(&out);
                on_instance(out);
            })
    }

    fn get_instance_objects_metered(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<Tag>,
        meter: &crate::backend::TransferMeter,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        let _foreground = self.foreground();
        self.inner
            .get_instance_objects_metered(items, stop_tag, meter, &mut |out| {
                self.record_outcome(&out);
                on_instance(out);
            })
    }

    fn get_instance_files(
        &self,
        items: &[InstanceRef],
        on_file: &mut crate::backend::OnBatchResult<'_, PathBuf>,
    ) {
        let _foreground = self.foreground();
        self.inner
            .get_instance_files(items, &mut |index, item, result| {
                if let Ok(path) = &result {
                    self.record_path(
                        &item.study_uid,
                        &item.series_uid,
                        &item.sop_uid,
                        &item.sop_class_uid,
                        path,
                    );
                }
                on_file(index, item, result);
            });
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

/// Wrap a freshly built backend so its retrievals are recorded, keeping the
/// reference/delete side-handles (which never fetch instances) undecorated.
pub struct RecordedBackend {
    pub backend: Arc<dyn DicomBackend>,
    pub reference: Option<Arc<dyn ReferenceQueryable>>,
    pub delete: Option<Arc<dyn DeleteCapable>>,
    pub watch: Option<Arc<dyn crate::backend::watch::WatchableRoot>>,
    pub changes: Option<Arc<dyn crate::backend::watch::ChangeFeed>>,
    pub delta: Option<Arc<dyn crate::backend::delta::DeltaProbe>>,
    /// In-place editing (plan-55); never fetches through the decorator.
    pub edit: Option<Arc<dyn crate::backend::edit::EditableStore>>,
    pub record: Arc<InstanceRecord>,
}

/// The instance cache a connection's retrievals go through, if any: only
/// while caching is on globally (`global` is `Some`) **and** the connection
/// opted in itself (plan-50 §5.3). Both are opt-in, so the default is `None`
/// and no decorator is installed.
fn instance_cache_for(
    connection: &crate::config::Connection,
    global: Option<crate::instance_cache::InstanceCache>,
) -> Option<crate::instance_cache::InstanceCache> {
    global.filter(|_| connection.instance_cache())
}

/// Build a connection's backend and wrap it in a [`RecordingBackend`] —
/// around a [`CachingBackend`](super::caching_backend::CachingBackend) when
/// the connection's instances are cached, so cached instances are still
/// recorded.
pub fn build_recording_backend(connection: crate::config::Connection) -> RecordedBackend {
    let archive_key = crate::sqlite_cache::archive_key(&connection);
    let activity = ArchiveActivity::for_archive(&archive_key);
    let cache = instance_cache_for(&connection, crate::instance_cache::global());
    let built = super::build_backend(connection);
    let inner = match cache {
        Some(cache) => {
            cache.set_archive_enabled(&archive_key, true);
            Arc::new(super::caching_backend::CachingBackend::new(
                built.backend,
                cache,
                archive_key,
            )) as Arc<dyn DicomBackend>
        }
        None => built.backend,
    };
    let (backend, record) = RecordingBackend::wrap(inner, Some(activity));
    RecordedBackend {
        backend,
        reference: built.reference,
        delete: built.delete,
        watch: built.watch,
        changes: built.changes,
        delta: built.delta,
        edit: built.edit,
        record,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(sop: &str, patient: Option<(&str, &str)>) -> RecordedInstance {
        RecordedInstance {
            study_uid: "1.2".to_owned(),
            series_uid: "1.2.3".to_owned(),
            sop_uid: sop.to_owned(),
            sop_class_uid: "1.2.840.10008.5.1.4.1.1.2".to_owned(),
            patient: patient.map(|(id, name)| PatientAttrs {
                id: id.to_owned(),
                name: name.to_owned(),
                ..Default::default()
            }),
        }
    }

    /// The same instance fetched repeatedly is one bundle entry; unioning two
    /// connections' sets keeps every distinct SOP UID.
    #[test]
    fn record_set_dedups_and_unions() {
        let a = InstanceRecord::default();
        a.record(entry("1.1", Some(("P1", "DOE^JANE"))));
        a.record(entry("1.1", Some(("P1", "DOE^JANE"))));
        a.record(entry("1.2", Some(("P1", "DOE^JANE"))));
        let b = InstanceRecord::default();
        b.record(entry("1.2", Some(("P1", "DOE^JANE"))));
        b.record(entry("1.3", Some(("P2", "ROE^RICHARD"))));

        assert_eq!(a.snapshot().len(), 2);

        let mut union: Vec<RecordedInstance> = a.snapshot();
        union.extend(b.snapshot());
        union.sort_by(|l, r| l.sop_uid.cmp(&r.sop_uid));
        union.dedup_by(|l, r| l.sop_uid == r.sop_uid);
        let sops: Vec<&str> = union.iter().map(|e| e.sop_uid.as_str()).collect();
        assert_eq!(sops, vec!["1.1", "1.2", "1.3"]);
    }

    /// A path-only fetch with an unreadable header is upgraded once the same
    /// instance is parsed, rather than staying patient-less.
    #[test]
    fn later_record_fills_missing_patient() {
        let rec = InstanceRecord::default();
        rec.record(entry("1.1", None));
        rec.record(entry("1.1", Some(("P1", "DOE^JANE"))));
        let snap = rec.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].patient.as_ref().unwrap().key(), ("P1", "DOE^JANE"));
    }

    /// Both switches are opt-in: with either off, no cache decorator is
    /// installed and the backend behaves exactly as without plan-50.
    #[test]
    fn instance_cache_needs_both_switches() {
        use crate::config::{Connection, DicomWebConfig, FileSystemConfig};
        use crate::instance_cache::{InstanceCache, Limits};

        let dir =
            std::env::temp_dir().join(format!("dicom_browser_ic_switch_{}", std::process::id()));
        let cache = || Some(InstanceCache::at(&dir, Limits::default()));
        let mut web = DicomWebConfig::new("https://pacs.example/dicomweb");

        let off = Connection::DicomWeb(web.clone());
        assert!(
            instance_cache_for(&off, cache()).is_none(),
            "connection off"
        );
        web.instance_cache = true;
        let on = Connection::DicomWeb(web);
        assert!(instance_cache_for(&on, None).is_none(), "global off");
        assert!(instance_cache_for(&on, cache()).is_some(), "both on");

        let fs = Connection::FileSystem(FileSystemConfig::new("/data"));
        assert!(
            instance_cache_for(&fs, cache()).is_none(),
            "filesystem never"
        );
    }

    /// Patient-scoped export: filtering one connection's set by patient key
    /// keeps only that patient's instances, and drops unknown-patient entries.
    #[test]
    fn patient_filter_keeps_one_patient() {
        let rec = InstanceRecord::default();
        rec.record(entry("1.1", Some(("P1", "DOE^JANE"))));
        rec.record(entry("1.2", Some(("P2", "ROE^RICHARD"))));
        rec.record(entry("1.3", Some((" P1 ", " DOE^JANE "))));
        rec.record(entry("1.4", None));

        let want = PatientAttrs {
            id: "P1".to_owned(),
            name: "DOE^JANE".to_owned(),
            ..Default::default()
        };
        let kept: Vec<String> = rec
            .snapshot()
            .into_iter()
            .filter(|e| e.patient.as_ref().is_some_and(|p| p.key() == want.key()))
            .map(|e| e.sop_uid)
            .collect();
        assert_eq!(kept, vec!["1.1".to_owned(), "1.3".to_owned()]);
    }
}
