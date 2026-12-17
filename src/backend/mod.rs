pub mod activity;
pub mod atna_gate;
pub mod auditing_backend;
pub mod caching_backend;
pub mod delete;
pub mod delta;
pub mod dicomweb;
pub mod dimse;
pub mod edit;
pub mod fhir;
pub mod filesystem;
pub mod recording_backend;
pub mod reference_closure;
pub mod references;
pub mod scope_fetch;
pub mod send_rs;
pub mod tls;
pub mod trans_move;
pub mod watch;
pub mod zip_writer;

mod address;
mod cancel;
mod modality;
mod model;
mod raw_find;
mod retrieve;
mod store;
mod transfer;

pub use address::*;
pub use cancel::*;
pub use modality::*;
pub use model::*;
pub use raw_find::*;
pub use retrieve::*;
pub use send_rs::{
    SendRsResult, SendRsScope, SendRsStatus, new_transaction_uid, parse_send_result,
};
pub use store::*;
pub use transfer::*;

use dicom_object::{DefaultDicomObject, InMemDicomObject};
use std::path::PathBuf;
use std::sync::Arc;

use crate::backend::delete::DeleteCapable;
use crate::backend::delta::DeltaProbe;
use crate::backend::edit::EditableStore;
use crate::backend::references::ReferenceQueryable;
use crate::backend::watch::{ChangeFeed, WatchableRoot};
use crate::config::Connection;
use crate::dicomhelper::raw_bytes::RawInstance;

// ---------------------------------------------------------------------------
// Backend factory
// ---------------------------------------------------------------------------

/// The runtime backend handles built from a [`Connection`]. `reference` is only
/// populated for the filesystem backend; `delete` for backends that support
/// deletion (DICOMweb via a non-standard extension, filesystem); `watch` for
/// backends whose storage is a directory tree the OS can report changes for
/// (filesystem only); `changes` for backends that can ask the server what
/// changed since a cursor (DICOMweb, and only against a server that advertises
/// the feed); `delta` for backends that can be asked what changed since a
/// stored probe state more cheaply than by listing everything (plan-46 §4.4).
pub struct BuiltBackend {
    pub backend: Arc<dyn DicomBackend>,
    pub reference: Option<Arc<dyn ReferenceQueryable>>,
    pub delete: Option<Arc<dyn DeleteCapable>>,
    pub watch: Option<Arc<dyn WatchableRoot>>,
    pub changes: Option<Arc<dyn ChangeFeed>>,
    /// `None` means "always sweep" — either the backend has no cheaper
    /// question to ask, or the connection was set to
    /// [`ArchiveCacheMode::Off`](crate::config::ArchiveCacheMode::Off), which
    /// is the single place the per-connection opt-out is honoured (plan-46
    /// §6.3).
    pub delta: Option<Arc<dyn DeltaProbe>>,
    /// Instances that may be edited in place: the filesystem backend only
    /// (plan-55).
    pub edit: Option<Arc<dyn EditableStore>>,
}

/// Instantiate the runtime backend(s) for a connection. Centralizes the
/// per-variant construction that was previously duplicated across navigation
/// and trans-move (and is now also used by the workspace loader).
pub fn build_backend(connection: Connection) -> BuiltBackend {
    // ATNA mode refuses unauthenticated nodes (plan-70 §3): the tab gets a
    // backend that fails every call with the reason, and no side handles, so
    // no probe or feed reaches the server either.
    if let Some(reason) = atna_gate::refusal(&connection) {
        return BuiltBackend {
            backend: Arc::new(atna_gate::RefusedBackend::new(&connection, reason)),
            reference: None,
            delete: None,
            watch: None,
            changes: None,
            delta: None,
            edit: None,
        };
    }
    // A connection whose archive may not be remembered at all gets no probe:
    // every probe's answer is only meaningful against a stored snapshot and a
    // stored probe state, and `Off` says there is neither (plan-46 §6.3).
    let probes = connection.archive_cache() != crate::config::ArchiveCacheMode::Off;
    // Network transfers are audited (plan-70 §4); the side handles never
    // move instances. The filesystem backend is no network node.
    let audited = auditing_backend::AuditingBackend::wrap;
    match connection {
        Connection::Dimse(cfg) => BuiltBackend {
            backend: audited(
                Arc::new(dimse::DimseBackend::new(cfg.clone())),
                crate::audit::Peer::dimse(&cfg.address),
            ),
            reference: None,
            delete: None,
            watch: None,
            changes: None,
            delta: None,
            edit: None,
        },
        Connection::DicomWeb(cfg) => {
            let peer = crate::audit::Peer::http(&cfg.address);
            let dw = Arc::new(dicomweb::DicomwebBackend::new(cfg));
            BuiltBackend {
                delete: Some(Arc::clone(&dw) as Arc<dyn DeleteCapable>),
                changes: Some(Arc::clone(&dw) as Arc<dyn ChangeFeed>),
                delta: probes.then(|| Arc::clone(&dw) as Arc<dyn DeltaProbe>),
                backend: audited(dw, peer),
                reference: None,
                watch: None,
                edit: None,
            }
        }
        Connection::Fhir(cfg) => BuiltBackend {
            backend: audited(
                Arc::new(fhir::FhirBackend::new(cfg.clone())),
                crate::audit::Peer::http(&cfg.address),
            ),
            reference: None,
            delete: None,
            watch: None,
            changes: None,
            delta: None,
            edit: None,
        },
        Connection::FileSystem(cfg) => {
            // One index per root (plan-84 §2).
            let db_path = filesystem::index_files::index_path_for_root(&cfg.address);
            let root = PathBuf::from(&cfg.address);
            let fs = Arc::new(filesystem::FilesystemBackend::new(cfg, db_path));
            BuiltBackend {
                reference: Some(Arc::clone(&fs) as Arc<dyn ReferenceQueryable>),
                delete: Some(Arc::clone(&fs) as Arc<dyn DeleteCapable>),
                watch: Some(Arc::clone(&fs) as Arc<dyn WatchableRoot>),
                edit: Some(Arc::clone(&fs) as Arc<dyn EditableStore>),
                changes: None,
                delta: None,
                // What is stored into a folder leaves the archives: an Export.
                backend: auditing_backend::AuditingBackend::wrap_folder(fs, &root),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Top-level query observer
// ---------------------------------------------------------------------------

/// Receives what a running top-level query learns before it returns
/// (plan-45 §3.2).
pub trait StudyQueryObserver {
    /// `(processed, total, parsed)`; `total == 0` means the total is not known
    /// yet (a filesystem scan still enumerating).
    fn progress(&mut self, _processed: usize, _total: usize, _parsed: usize) {}

    /// Patients and studies known so far. Additive and allowed to repeat: a
    /// patient already delivered may come again with more studies, and a study
    /// may come again. The receiver merges by `(patient_id, study_uid)`, so a
    /// backend never needs to remember what it sent. Studies carry
    /// `load_state = NotLoaded` and no series.
    fn partial(&mut self, _patients: Vec<Patient>) {}

    /// Whether [`partial`](Self::partial) is consumed. A backend may skip
    /// work that only exists to produce partials (the filesystem backend's
    /// warm-index snapshot) when it is not.
    fn wants_partials(&self) -> bool {
        false
    }
}

/// An observer that wants nothing.
impl StudyQueryObserver for () {}

/// An observer that only forwards progress, for callers of the older
/// closure-based entry points.
pub struct ProgressObserver<F: FnMut(usize, usize, usize)>(pub F);

impl<F: FnMut(usize, usize, usize)> StudyQueryObserver for ProgressObserver<F> {
    fn progress(&mut self, processed: usize, total: usize, parsed: usize) {
        (self.0)(processed, total, parsed)
    }
}

// ---------------------------------------------------------------------------
// Backend trait
// ---------------------------------------------------------------------------

pub trait DicomBackend: Send + Sync {
    fn name(&self) -> &str;

    /// Optional backend shutdown hook.
    ///
    /// Implementations can use this to flush/close external resources.
    fn shutdown(&self) -> Result<(), BackendError> {
        Ok(())
    }

    /// Study Root C-FIND at STUDY level (also returns patient attributes).
    /// Results are grouped into `Patient` objects, each with studies.
    /// Studies are returned with `load_state = NotLoaded`; series are empty.
    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError>;

    /// Optional progress-aware variant of `query_studies`.
    ///
    /// Callback arguments are `(processed_files, total_files, parsed_files)`.
    /// Backends without natural progress reporting can rely on this default.
    fn query_studies_with_progress(
        &self,
        query: &StudyQuery,
        _on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies(query)
    }

    /// Cancellable, progress-aware, streaming variant of the top-level query.
    ///
    /// The `cancel` handle carries an explicit stop, set only when the user
    /// stops the query — nothing cancels it on a timer, so a slow-but-healthy
    /// query (indexing a large folder on a network share) runs to completion.
    /// Backends override this to abort promptly once
    /// [`QueryCancel::is_cancelled`] becomes true, to report progress, and to
    /// hand over patients as they become known through
    /// [`StudyQueryObserver::partial`] so the tree fills in while the query
    /// runs (plan-45). The **returned value stays authoritative**: it is the
    /// complete result, and partials are only a preview of it. The default
    /// implementation ignores cancellation, emits no partials and simply runs
    /// to completion.
    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        _cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_with_progress(query, &mut |processed, total, parsed| {
            observer.progress(processed, total, parsed)
        })
    }

    /// Study Root C-FIND at SERIES level for a given Study Instance UID.
    /// Returns series with `load_state = NotLoaded`; instances are empty.
    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError>;

    /// Stream Study Root C-FIND SERIES level results incrementally.
    ///
    /// Default implementation falls back to `query_series` and emits all
    /// results in one batch for backends without native streaming support.
    fn query_series_stream(
        &self,
        study_instance_uid: &str,
        on_series: &mut dyn FnMut(Series),
    ) -> Result<(), BackendError> {
        let all = self.query_series(study_instance_uid)?;
        for series in all {
            on_series(series);
        }
        Ok(())
    }

    /// Study Root C-FIND at IMAGE level for a given Study + Series Instance UID.
    ///
    /// `modality` is the series modality (e.g. "CT", "RTSTRUCT") and is used to
    /// select which optional return keys / includefield parameters to request.
    /// Pass `""` when the modality is unknown.
    fn query_instances(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
    ) -> Result<Vec<Instance>, BackendError>;

    /// IMAGE-level query returning each instance's identifier as a data set,
    /// with `keys` requested on top of the usual [`query_instances`]
    /// return keys (plan-57).
    ///
    /// `keys` is a template in C-FIND identifier form: top-level return keys,
    /// and sequence keys holding one item of nested return keys (PS3.4
    /// C.2.2.1.3). DIMSE merges it into the identifier as is; DICOMweb turns
    /// each leaf into a dotted `includefield` path.
    ///
    /// `Ok(None)`: this backend cannot ask (the default — filesystem, FHIR). A
    /// query the archive refuses is `Err`, never an empty `Ok`: a caller diffing
    /// the answer against a cache would otherwise read every row as gone.
    ///
    /// [`query_instances`]: Self::query_instances
    fn query_instances_with_keys(
        &self,
        _study_instance_uid: &str,
        _series_instance_uid: &str,
        _modality: &str,
        _keys: &InMemDicomObject,
    ) -> Result<Option<Vec<(Instance, InMemDicomObject)>>, BackendError> {
        Ok(None)
    }

    /// Retrieve a single SOP instance as a Part-10 file path.
    /// The default implementation calls `get_instance_object` and writes a temp file;
    /// file-backed backends (filesystem) override this to return the real path directly.
    fn get_instance(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<std::path::PathBuf, BackendError> {
        let obj = self.get_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        write_scratch_file(&obj)
    }

    /// Retrieve a single SOP instance as a parsed DICOM object (including meta).
    /// The default implementation calls `get_instance` and parses the Part-10 file.
    /// Backends can override this to avoid writing to disk.
    fn get_instance_object(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        let path = self.get_instance(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        crate::dicomhelper::open::open_lenient(&path).map_err(BackendError)
    }

    /// [`get_instance_object`](Self::get_instance_object) for an
    /// [`InstanceRef`] (plan-77 phase 1). Provided, never overridden: a
    /// backend implements the four-string form, callers that hold an
    /// `InstanceRef` use this one.
    fn get_object(&self, instance: &InstanceRef) -> Result<DefaultDicomObject, BackendError> {
        self.get_instance_object(
            &instance.study_uid,
            &instance.series_uid,
            &instance.sop_uid,
            &instance.sop_class_uid,
        )
    }

    /// [`get_instance_object`](Self::get_instance_object), plus the
    /// instance's encoded bytes as this backend got them, when it has them
    /// (plan-74): the file of a folder connection, the Part-10 body of a
    /// DICOMweb retrieval, the data set a DIMSE retrieval received. `None`
    /// when there never were DICOM bytes (DICOM JSON).
    ///
    /// Received bytes come back whole ([`RawBytes::Full`]); the caller cuts
    /// them with [`RawInstance::into_kept`] before handing them to the UI.
    /// Wrappers must forward this: the default silently loses the bytes.
    ///
    /// [`RawBytes::Full`]: crate::dicomhelper::raw_bytes::RawBytes::Full
    fn get_instance_object_raw(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<(DefaultDicomObject, Option<RawInstance>), BackendError> {
        let obj = self.get_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        Ok((obj, None))
    }

    /// Retrieve a single SOP instance parsed only up to `stop_tag` (exclusive).
    ///
    /// This is a lightweight variant of [`get_instance_object`](Self::get_instance_object)
    /// for callers that only need header-level attributes and reference sequences and
    /// want to avoid materialising heavy trailing payloads (RT Dose pixel data, RT
    /// Structure Set contour sequences, image pixel data). `stop_tag` follows
    /// `dicom-object`'s `read_until` semantics: reading ends at the first root-dataset
    /// element whose tag is `>= stop_tag`, and that element is excluded.
    ///
    /// The default implementation ignores `stop_tag` and reads the full object, which
    /// is correct for backends that cannot bound the read (e.g. DIMSE C-GET, which
    /// always transfers the whole instance). Backends that read from a seekable/local
    /// source (filesystem) or already hold the bytes (DICOMweb) override this to skip
    /// parsing the trailing payload.
    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
        _stop_tag: dicom_core::Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        self.get_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )
    }

    /// Retrieve a set of instances, delivering each as it completes (plan-32).
    ///
    /// Results arrive in **completion order, not submission order** — every
    /// [`RetrieveOutcome`] carries the `InstanceRef` (and its index in `items`)
    /// that it answers, so callers can re-associate an out-of-order object with
    /// the reference that asked for it.
    ///
    /// `stop_tag` follows [`get_instance_object_until`](Self::get_instance_object_until)
    /// semantics; `None` reads the full object. One instance failing does **not**
    /// abort the batch: the error is delivered for that item and the rest
    /// continue. The returned `Result` reports only batch-level failure.
    ///
    /// The default implementation is serial. Backends that can retrieve in
    /// parallel (DIMSE, filesystem) override this and report their budget
    /// through [`retrieve_parallelism`](Self::retrieve_parallelism).
    fn get_instance_objects(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        for (index, item) in items.iter().enumerate() {
            let object = match stop_tag {
                Some(tag) => self.get_instance_object_until(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    &item.sop_class_uid,
                    tag,
                ),
                None => self.get_instance_object(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    &item.sop_class_uid,
                ),
            };
            on_instance(RetrieveOutcome {
                item,
                index,
                object,
            });
        }
        Ok(())
    }

    /// [`get_instance_objects`](Self::get_instance_objects), also feeding
    /// `meter` bytes as they arrive so a caller blocked on a few large objects
    /// can show movement. Backends that cannot observe their transfer (or
    /// whose objects are local) keep this default, which ignores the meter;
    /// wrappers must forward it.
    fn get_instance_objects_metered(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        _meter: &TransferMeter,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.get_instance_objects(items, stop_tag, on_instance)
    }

    /// Retrieve a set of instances as Part-10 files, delivering each path as
    /// it completes (completion order, as for
    /// [`get_instance_objects`](Self::get_instance_objects)).
    ///
    /// A path [`is_scratch_retrieval`] recognises is a throwaway copy the
    /// caller owns and should delete; any other path is the backend's own file
    /// (filesystem backend) and must be left alone.
    ///
    /// The default runs [`get_instance`](Self::get_instance) over a pool of
    /// [`retrieve_parallelism`](Self::retrieve_parallelism) workers. The DIMSE
    /// backend overrides it so a C-MOVE connection can move a whole series in
    /// one request.
    fn get_instance_files(&self, items: &[InstanceRef], on_file: &mut OnBatchResult<'_, PathBuf>) {
        run_batch_with(
            items,
            self.retrieve_parallelism(),
            |item| {
                self.get_instance(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    &item.sop_class_uid,
                )
            },
            on_file,
        );
    }

    /// Whether a caller that discovers instances series by series should hand
    /// each series to [`get_instance_files`](Self::get_instance_files) as one
    /// batch instead of instance by instance — true when the backend can move
    /// a whole series in a single request (DIMSE C-MOVE in series mode).
    fn prefers_series_batches(&self) -> bool {
        false
    }

    /// Whether a `stop_tag` given to a retrieve bounds the **transfer**, not
    /// only the parse: the object is read no further than the stop tag, so
    /// asking for an RT Dose up to Pixel Data costs its header, not its grid.
    ///
    /// Callers that would otherwise read a heavy payload just to use it once
    /// (the RT bundle sweep's dose previews) ask for the header first and
    /// fetch the rest later only where this holds; elsewhere the whole object
    /// crosses the wire regardless, so they may as well use it at once.
    fn stop_tag_bounds_transfer(&self) -> bool {
        false
    }

    /// How many retrievals may usefully run in parallel against this backend.
    ///
    /// The DIMSE backend returns its association budget so the retrieval pool
    /// and the association semaphore share **one** limit (plan-10 §8, plan-32
    /// §3.3). The default is serial, matching the default
    /// [`get_instance_objects`](Self::get_instance_objects).
    fn retrieve_parallelism(&self) -> usize {
        1
    }

    /// Retrieve all instances in a series as parsed DICOM objects.
    /// The default implementation queries the instance list and hands it to
    /// [`get_instance_objects`](Self::get_instance_objects), so every backend
    /// inherits that backend's one concurrency policy.
    /// Backends with series-level retrieval (DIMSE) override this directly.
    fn get_series_objects(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        self.get_series_objects_with_total(
            study_instance_uid,
            series_instance_uid,
            &mut |_| {},
            on_instance,
        )
    }

    /// Like [`get_series_objects`](Self::get_series_objects), but reports the
    /// instance count through `on_total` as soon as it is known — before the
    /// first object arrives — so the UI can show a determinate progress bar
    /// instead of an indeterminate spinner (plan-32 §3.6).
    ///
    /// `on_total` is called at most once, and not at all when the count cannot
    /// be established up front.
    fn get_series_objects_with_total(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let instances = self.query_instances(study_instance_uid, series_instance_uid, "")?;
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
        on_total(items.len());

        // Partial success is useful (a volume missing one slice still opens),
        // but a series where *nothing* arrived must surface an error rather
        // than look like an empty series — so keep the first failure and
        // report it only if no instance made it through.
        let mut received = 0usize;
        let mut first_error: Option<BackendError> = None;
        self.get_instance_objects(&items, None, &mut |out| match out.object {
            Ok(obj) => {
                received += 1;
                on_instance(obj);
            }
            Err(e) => {
                log::warn!(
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

    /// Resolve on-disk Part-10 file paths for every instance of a series, as
    /// `(sop_instance_uid, path)` pairs, when this backend stores its
    /// instances as local files. Returns `None` for remote backends (DIMSE,
    /// DICOMweb, FHIR); callers then retrieve instances through
    /// [`get_instance_object`](Self::get_instance_object) instead. The
    /// filesystem backend overrides this so bulk senders (trans-move) can
    /// resolve a whole series in one index query and open the files directly,
    /// rather than paying one DB round-trip per instance.
    fn local_series_paths(
        &self,
        _study_instance_uid: &str,
        _series_instance_uid: &str,
    ) -> Option<Vec<(String, PathBuf)>> {
        None
    }

    /// Store a single SOP instance (C-STORE / STOW-RS / file copy depending on backend).
    /// `file_path` points to a DICOM Part-10 file on disk.
    #[allow(dead_code)]
    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError>;

    /// Store a single SOP instance from an in-memory DICOM object (no disk I/O).
    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError>;

    /// Store a batch of instances of one SOP class, reporting a [`StoreOutcome`]
    /// per instance as it completes. The DIMSE backend overrides this to send
    /// all instances over a single association (one presentation context for
    /// `sop_class_uid`, proposing `proposed_ts` when non-empty); the default
    /// falls back to one `store_instance_object` call per instance.
    fn store_shard(
        &self,
        _sop_class_uid: &str,
        _proposed_ts: &[String],
        items: &mut dyn Iterator<Item = StoreItem>,
        on_result: &mut dyn FnMut(StoreOutcome),
    ) -> Result<(), StoreShardError> {
        for item in items {
            let error = match item.object {
                Ok(obj) => self
                    .store_instance_object(&obj)
                    .err()
                    .map(|e| format!("store: {e}")),
                Err(e) => Some(e),
            };
            on_result(StoreOutcome {
                number: item.number,
                error,
            });
        }
        Ok(())
    }

    /// How many `store_shard` calls may usefully run in parallel against this
    /// target. The DIMSE backend returns its `max_associations` so the shard
    /// pool and the association semaphore share one limit.
    fn store_parallelism(&self) -> usize {
        8
    }

    /// Preferred number of instances per store shard.
    fn store_chunk_size(&self) -> usize {
        25
    }

    /// Returns `Some` when this backend can act as a SEND-RS User Agent.
    /// Only DICOMweb backends implement this; DIMSE and FileSystem return `None`.
    fn as_send_rs_capable(&self) -> Option<&dyn SendRsCapable> {
        None
    }

    /// Returns `Some` when this backend can issue a C-MOVE to an external AET.
    /// Only DIMSE backends implement this; DICOMweb and FileSystem return `None`.
    fn as_cmove_push_capable(&self) -> Option<&dyn CMovePushCapable> {
        None
    }

    /// Raw FHIR `ImagingStudy` resource for a study, from this backend's cache
    /// (populated when the study tree was listed). Only the FHIR backend returns
    /// `Some`; others return `None`. Cache-only — performs no network I/O.
    fn fhir_imaging_study(&self, _study_instance_uid: &str) -> Option<serde_json::Value> {
        None
    }

    /// Send `req` as is and report every response through `on_event`
    /// (plan-83 phase 2); see [`FindEvent`] for the contract. `Err` only for
    /// a transport failure, or when the backend cannot send raw queries (the
    /// default, [`RAW_FIND_UNSUPPORTED`]).
    ///
    /// A backend that wraps another must delegate this: the default would
    /// quietly turn the feature off behind the wrapper.
    fn raw_find(
        &self,
        _req: &RawFindRequest,
        _cancel: &QueryCancel,
        _on_event: &mut dyn FnMut(FindEvent),
    ) -> Result<(), BackendError> {
        Err(BackendError(RAW_FIND_UNSUPPORTED.to_owned()))
    }
}

/// Run a connectivity check (C-ECHO for DIMSE, a probe request for the others)
/// for any configured connection, returning a human-readable success message or
/// error. Dispatches to the per-transport `echo` in each backend submodule.
pub fn echo_connection(conn: &Connection) -> Result<String, String> {
    if let Some(reason) = atna_gate::refusal(conn) {
        return Err(reason);
    }
    match conn {
        Connection::Dimse(cfg) => dimse::echo(cfg).map(|_| "C-ECHO OK".to_owned()),
        Connection::DicomWeb(cfg) => dicomweb::echo(cfg),
        Connection::Fhir(cfg) => fhir::echo(cfg),
        Connection::FileSystem(cfg) => filesystem::echo(cfg),
    }
}
