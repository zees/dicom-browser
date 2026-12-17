//! A [`DicomBackend`] decorator that reports network transfers to the audit
//! trail as *DICOM Instances Transferred* (plan-70 §4).
//!
//! [`build_backend`](super::build_backend) installs it around the DIMSE,
//! DICOMweb and FHIR backends — not the filesystem one — so every path that
//! builds a backend inherits it, and it sits under the instance cache
//! (decision 6): a cache hit never reaches it, because nothing crossed the
//! network.
//!
//! Like [`RecordingBackend`](super::recording_backend::RecordingBackend),
//! every method is delegated verbatim; the retrieve and store paths also
//! report what moved. Reporting reads attributes the objects already carry
//! (or a file header), and only while ATNA mode is on.
//!
//! Not reported here: a Send-RS or C-MOVE push, where this application only
//! asks one archive to send to another and no instance passes through it;
//! queries, which are audited at the wire layer, where the exact query is
//! known.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dicom_core::Tag;
use dicom_dictionary_std::tags;
use dicom_object::DefaultDicomObject;

use super::recording_backend::PatientAttrs;
use super::{
    BackendError, CMovePushCapable, DicomBackend, Instance, InstanceRef, Patient, QueryCancel,
    RetrieveOutcome, SendRsCapable, Series, StoreItem, StoreOutcome, StoreShardError, StudyQuery,
    StudyQueryObserver,
};
use crate::audit::{self, Direction, PatientRef, Peer};
use crate::dicomhelper::read::prim_str;

/// Reading a stored file's header stops here: past the SOP Class, the patient
/// module and the Study Instance UID.
const HEADER_STOP_TAG: Tag = tags::SERIES_INSTANCE_UID;

/// What the trail needs of one instance.
struct Moved {
    patient: PatientRef,
    study_uid: String,
    sop_class: String,
}

impl Moved {
    /// From a parsed object, with the call's UIDs where it lacks them (a
    /// bounded read can end before the patient module; the patient is then
    /// unknown).
    fn of_object(obj: &DefaultDicomObject, study_uid: &str, sop_class: &str) -> Self {
        let or = |tag, fallback: &str| {
            let v = prim_str(obj, tag);
            if v.is_empty() { fallback.to_owned() } else { v }
        };
        let p = PatientAttrs::from_object(obj);
        Self {
            patient: PatientRef {
                id: p.id,
                name: p.name,
            },
            study_uid: or(tags::STUDY_INSTANCE_UID, study_uid),
            sop_class: or(tags::SOP_CLASS_UID, sop_class),
        }
    }

    /// From a local Part-10 file, header only; `None` when it is not one.
    fn read_file(path: &Path) -> Option<Self> {
        match crate::dicomhelper::open::open_lenient_until(path, HEADER_STOP_TAG) {
            Ok(obj) => Some(Self::of_object(&obj, "", "")),
            Err(e) => {
                log::debug!("[AUDIT] no DICOM header in {}: {e}", path.display());
                None
            }
        }
    }

    /// [`Self::read_file`] for a file that must be an instance, with the
    /// call's UIDs as the fallback.
    fn of_file(path: &Path, study_uid: &str, sop_class: &str) -> Self {
        let mut moved = Self::read_file(path).unwrap_or_else(|| {
            log::warn!("[AUDIT] instance header unreadable: {}", path.display());
            Self {
                patient: PatientRef::default(),
                study_uid: String::new(),
                sop_class: String::new(),
            }
        });
        if moved.study_uid.is_empty() {
            moved.study_uid = study_uid.to_owned();
        }
        if moved.sop_class.is_empty() {
            moved.sop_class = sop_class.to_owned();
        }
        moved
    }

    fn instance(&self, ok: bool) -> audit::Instance<'_> {
        audit::Instance {
            patient: &self.patient,
            study_uid: &self.study_uid,
            sop_class: &self.sop_class,
            ok,
        }
    }
}

/// Record the local file `source`, written into the archive or folder
/// `destination` (a local path), as exported (plan-70 §5). `source` is read
/// for its patient and study: the original, for a de-identified copy
/// (`anonymized`, decision 8). A file that is not an instance (a manifest in
/// a `.dwz`) is not reported. A no-op while ATNA mode is off.
pub fn audit_export(destination: &Path, source: &Path, anonymized: bool, ok: bool) {
    if !audit::is_enabled() {
        return;
    }
    if let Some(moved) = Moved::read_file(source) {
        audit::exported(
            &audit::file_uri(destination),
            anonymized,
            &moved.instance(ok),
        );
    }
}

/// What the wrapped backend is to the trail.
enum Role {
    /// A network node: retrieves and stores are DICOM Instances Transferred.
    Peer(Peer),
    /// A local folder (`file:` URI): a store into it is an Export, a read
    /// from it nothing.
    Media(String),
}

/// Where transfers are reported: the audit trail, or a test's recorder.
trait TransferSink: Send + Sync {
    /// Whether to read instances at all.
    fn enabled(&self) -> bool;
    fn transferred(&self, role: &Role, direction: Direction, moved: Moved, ok: bool);
}

struct AuditTrail;

impl TransferSink for AuditTrail {
    fn enabled(&self) -> bool {
        audit::is_enabled()
    }

    fn transferred(&self, role: &Role, direction: Direction, moved: Moved, ok: bool) {
        match role {
            Role::Peer(peer) => audit::transferred(direction, peer, &moved.instance(ok)),
            Role::Media(destination) => audit::exported(destination, false, &moved.instance(ok)),
        }
    }
}

pub struct AuditingBackend {
    inner: Arc<dyn DicomBackend>,
    role: Role,
    sink: Arc<dyn TransferSink>,
}

impl AuditingBackend {
    /// Audit `inner`'s transfers with the network node `peer`.
    pub fn wrap(inner: Arc<dyn DicomBackend>, peer: Peer) -> Arc<dyn DicomBackend> {
        Self::with_role(inner, Role::Peer(peer))
    }

    /// Audit what is stored into the folder backend `inner`, rooted at
    /// `root`, as exported: a download, a transfer into a folder connection.
    pub fn wrap_folder(inner: Arc<dyn DicomBackend>, root: &Path) -> Arc<dyn DicomBackend> {
        Self::with_role(inner, Role::Media(audit::file_uri(root)))
    }

    fn with_role(inner: Arc<dyn DicomBackend>, role: Role) -> Arc<dyn DicomBackend> {
        Arc::new(Self {
            inner,
            role,
            sink: Arc::new(AuditTrail),
        })
    }

    fn report(&self, direction: Direction, moved: Moved, ok: bool) {
        self.sink.transferred(&self.role, direction, moved, ok);
    }

    /// Whether a retrieve through here crossed the network.
    fn reports_reads(&self) -> bool {
        matches!(self.role, Role::Peer(_)) && self.sink.enabled()
    }

    fn received(&self, obj: &DefaultDicomObject, study_uid: &str, sop_class: &str) {
        if self.reports_reads() {
            self.report(
                Direction::Received,
                Moved::of_object(obj, study_uid, sop_class),
                true,
            );
        }
    }

    fn received_file(&self, path: &Path, item: &InstanceRef) {
        if self.reports_reads() {
            self.report(
                Direction::Received,
                Moved::of_file(path, &item.study_uid, &item.sop_class_uid),
                true,
            );
        }
    }

    fn sent(&self, obj: &DefaultDicomObject, ok: bool) {
        if self.sink.enabled() {
            self.report(Direction::Sent, Moved::of_object(obj, "", ""), ok);
        }
    }
}
// Every method delegates, as in `RecordingBackend`: the trait defaults are
// serial or per-instance and would strip the wrapped backend's parallelism
// and its series-level retrieves.
impl DicomBackend for AuditingBackend {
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
        let path = self.inner.get_instance(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        self.received_file(
            &path,
            &InstanceRef::new(
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
                sop_class_uid,
            ),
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
        let obj = self.inner.get_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        self.received(&obj, study_instance_uid, sop_class_uid);
        Ok(obj)
    }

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
        let (obj, raw) = self.inner.get_instance_object_raw(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        self.received(&obj, study_instance_uid, sop_class_uid);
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
        let obj = self.inner.get_instance_object_until(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
            stop_tag,
        )?;
        self.received(&obj, study_instance_uid, sop_class_uid);
        Ok(obj)
    }

    fn get_series_objects_with_total(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        self.inner.get_series_objects_with_total(
            study_instance_uid,
            series_instance_uid,
            on_total,
            &mut |obj| {
                self.received(&obj, study_instance_uid, "");
                on_instance(obj);
            },
        )
    }

    fn get_instance_objects(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.inner
            .get_instance_objects(items, stop_tag, &mut |out| {
                if let Ok(obj) = &out.object {
                    self.received(obj, &out.item.study_uid, &out.item.sop_class_uid);
                }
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
        self.inner
            .get_instance_objects_metered(items, stop_tag, meter, &mut |out| {
                if let Ok(obj) = &out.object {
                    self.received(obj, &out.item.study_uid, &out.item.sop_class_uid);
                }
                on_instance(out);
            })
    }

    fn get_instance_files(
        &self,
        items: &[InstanceRef],
        on_file: &mut crate::backend::OnBatchResult<'_, PathBuf>,
    ) {
        self.inner
            .get_instance_files(items, &mut |index, item, result| {
                if let Ok(path) = &result {
                    self.received_file(path, item);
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

    fn store_instance(&self, file_path: &Path) -> Result<(), BackendError> {
        let result = self.inner.store_instance(file_path);
        if self.sink.enabled() {
            self.report(
                Direction::Sent,
                Moved::of_file(file_path, "", ""),
                result.is_ok(),
            );
        }
        result
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        let result = self.inner.store_instance_object(obj);
        self.sent(obj, result.is_ok());
        result
    }

    /// Outcomes name their instance by InstanceNumber, which need not be
    /// unique, so the instances handed to the store are queued per number
    /// and matched in order. One whose object could not even be fetched was
    /// never sent and is not reported.
    fn store_shard(
        &self,
        sop_class_uid: &str,
        proposed_ts: &[String],
        items: &mut dyn Iterator<Item = StoreItem>,
        on_result: &mut dyn FnMut(StoreOutcome),
    ) -> Result<(), StoreShardError> {
        if !self.sink.enabled() {
            return self
                .inner
                .store_shard(sop_class_uid, proposed_ts, items, on_result);
        }
        let handed: RefCell<HashMap<String, VecDeque<Option<Moved>>>> = RefCell::default();
        let mut tapped = items.inspect(|item| {
            let moved = item
                .object
                .as_ref()
                .ok()
                .map(|obj| Moved::of_object(obj, "", sop_class_uid));
            handed
                .borrow_mut()
                .entry(item.number.clone())
                .or_default()
                .push_back(moved);
        });
        let result = self
            .inner
            .store_shard(sop_class_uid, proposed_ts, &mut tapped, &mut |out| {
                let moved = handed
                    .borrow_mut()
                    .get_mut(&out.number)
                    .and_then(VecDeque::pop_front)
                    .flatten();
                if let Some(moved) = moved {
                    self.report(Direction::Sent, moved, out.error.is_none());
                }
                on_result(out);
            });
        // A fatal shard error: the instances handed over but not reported
        // were not stored. A retryable one comes before any instance moved,
        // and the caller sends the shard again.
        if let Err(StoreShardError::Fatal(_)) = &result {
            for moved in handed.into_inner().into_values().flatten().flatten() {
                self.report(Direction::Sent, moved, false);
            }
        }
        result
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

    fn raw_find(
        &self,
        req: &crate::backend::RawFindRequest,
        cancel: &QueryCancel,
        on_event: &mut dyn FnMut(crate::backend::FindEvent),
    ) -> Result<(), BackendError> {
        self.inner.raw_find(req, cancel, on_event)
    }
}

#[cfg(test)]
mod tests;
