pub mod delete;
pub mod dicomweb;
pub mod dimse;
pub mod fhir;
pub mod filesystem;
pub mod references;
pub mod send_rs;
pub mod tls;
pub mod trans_move;
pub mod zip_writer;

pub use send_rs::{
    SendRsResult, SendRsScope, SendRsStatus, new_transaction_uid, parse_send_result,
};

use dicom_object::{DefaultDicomObject, OpenFileOptions, file::ReadPreamble};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::config::{Connection, DicomWebConfig, DimseConfig, FileSystemConfig};

// ---------------------------------------------------------------------------
// Query cancellation
// ---------------------------------------------------------------------------

/// Cooperative cancellation handle for a top-level patient/study query.
///
/// Carries an optional deadline (the "Query Time-Out" setting) plus an explicit
/// cancel flag. Backends check [`QueryCancel::check`] at natural boundaries and
/// bound their blocking network reads to [`QueryCancel::remaining`] so a slow or
/// hung query is aborted rather than left running.
#[derive(Clone)]
pub struct QueryCancel {
    deadline: Option<Instant>,
    flag: Arc<AtomicBool>,
}

impl QueryCancel {
    /// A handle that times out `secs` from now. `0` means no timeout.
    pub fn with_timeout(secs: u64) -> Self {
        Self {
            deadline: (secs > 0).then(|| Instant::now() + Duration::from_secs(secs)),
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A handle that never times out and is never cancelled (used by the
    /// non-cancellable query paths).
    pub fn none() -> Self {
        Self {
            deadline: None,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Signal cancellation from another thread (e.g. the UI timeout watchdog).
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    /// `true` once cancelled explicitly or the deadline has elapsed.
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || self.deadline.is_some_and(|dl| Instant::now() >= dl)
    }

    /// The instant this query should be abandoned, if a timeout was set.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Time left until the deadline (`None` = no deadline). Saturates at zero.
    pub fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|dl| dl.saturating_duration_since(Instant::now()))
    }

    /// Returns `Err` when the query has been cancelled or timed out.
    pub fn check(&self) -> Result<(), BackendError> {
        if self.is_cancelled() {
            Err(BackendError("Query cancelled (timed out)".to_owned()))
        } else {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Lazy-load state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub enum LoadState {
    #[default]
    NotLoaded,
    Loading,
    Loaded,
    Error(String),
}

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DicomAttribute {
    pub tag: String,  // e.g. "(0010,0010)"
    pub name: String, // e.g. "Patient Name"
    pub value: String,
}

impl DicomAttribute {
    pub fn new(tag: &str, name: &str, value: &str) -> Self {
        Self {
            tag: tag.to_owned(),
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Instance {
    pub sop_instance_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
    pub attributes: Vec<DicomAttribute>,
}

#[derive(Debug, Clone)]
pub struct Series {
    pub series_instance_uid: String,
    pub series_number: String,
    pub modality: String,
    pub series_description: String,
    /// Raw DICOM DA string (0008,0021), empty when not available.
    pub series_date: String,
    /// Raw DICOM TM string (0008,0031), empty when not available.
    pub series_time: String,
    pub instances: Vec<Instance>,
    pub attributes: Vec<DicomAttribute>,
    /// Server-reported instance count (NumberOfSeriesRelatedInstances, 0020,1209).
    /// `None` when the source did not provide it.
    pub number_of_series_related_instances: Option<usize>,
    /// Whether instance-level data has been fetched.
    pub load_state: LoadState,
}

#[derive(Debug, Clone)]
pub struct Study {
    pub study_instance_uid: String,
    pub study_date: String,
    pub study_description: String,
    /// Populated from the study query but not shown in the tree label; kept as
    /// part of the data model (also available via `attributes`).
    #[allow(dead_code)]
    pub accession_number: String,
    pub series: Vec<Series>,
    pub attributes: Vec<DicomAttribute>,
    /// Whether series-level data has been fetched.
    pub load_state: LoadState,
}

#[derive(Debug, Clone)]
pub struct Patient {
    pub patient_id: String,
    pub patient_name: String,
    pub birth_date: String,
    pub sex: String,
    pub studies: Vec<Study>,
    pub attributes: Vec<DicomAttribute>,
}

// ---------------------------------------------------------------------------
// Query filter for Study Root C-FIND at STUDY level
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct StudyQuery {
    /// Patient name, supports DICOM wildcards (* and ?).
    pub patient_name: Option<String>,
    pub patient_id: Option<String>,
    /// Study date range start YYYYMMDD (inclusive).
    pub date_from: Option<String>,
    /// Study date range end YYYYMMDD (inclusive).
    pub date_to: Option<String>,
    /// Modality filter, e.g. "CT" or "MR".
    pub modality: Option<String>,
    pub accession_number: Option<String>,
    pub study_description: Option<String>,
}

impl StudyQuery {
    /// Build the DICOM DA range string for QueryRetrieveLevel STUDY.
    /// Returns `None` if no date filter is set, or a string like
    /// "20240101", "20240101-20241231", "-20241231", "20240101-".
    pub fn date_range(&self) -> Option<String> {
        match (&self.date_from, &self.date_to) {
            (None, None) => None,
            (Some(f), None) => Some(format!("{}-", f)),
            (None, Some(t)) => Some(format!("-{}", t)),
            (Some(f), Some(t)) => Some(format!("{}-{}", f, t)),
        }
    }
}

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BackendError(pub String);

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<String> for BackendError {
    fn from(s: String) -> Self {
        BackendError(s)
    }
}

impl From<&str> for BackendError {
    fn from(s: &str) -> Self {
        BackendError(s.to_owned())
    }
}

// ---------------------------------------------------------------------------
// Batched store (plan-10) — shard-level store types
// ---------------------------------------------------------------------------

/// One instance queued for a batched store ([`DicomBackend::store_shard`]).
pub struct StoreItem {
    /// InstanceNumber, echoed back in [`StoreOutcome`] for progress display.
    pub number: String,
    /// The object to store, or the error message if fetching it failed
    /// (the store side reports it as a per-instance failure and moves on).
    pub object: Result<DefaultDicomObject, String>,
}

/// Per-instance result reported by [`DicomBackend::store_shard`].
#[derive(Debug)]
pub struct StoreOutcome {
    pub number: String,
    /// `None` = stored successfully.
    pub error: Option<String>,
}

/// Shard-level failure of [`DicomBackend::store_shard`].
pub enum StoreShardError {
    /// Transient failure to open the store channel (e.g. A-ASSOCIATE-RJ
    /// rejected-transient because the target is momentarily out of association
    /// slots). Guaranteed to be returned before any [`StoreOutcome`] was
    /// reported, so the caller may retry the whole shard after a backoff.
    Retryable(String),
    /// Hard failure; instances not yet reported through `on_result` were not
    /// stored and will not be by retrying.
    Fatal(BackendError),
}

/// Heuristic for retrying instance transfers on association-level errors
/// stringified by lower layers (e.g. the source PACS momentarily out of
/// association slots during a just-in-time retrieve).
pub fn is_retryable_transfer_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("association")
        || m.contains("connection refused")
        || m.contains("connection reset")
        || m.contains("timed out")
}

// ---------------------------------------------------------------------------
// Push-capable traits
// ---------------------------------------------------------------------------

/// Implemented by backends that can issue a SEND-RS transaction
/// (DICOMweb origin server pushes to a destination URL via STOW-RS).
pub trait SendRsCapable: Send + Sync {
    fn post_send_request(
        &self,
        scope: SendRsScope<'_>,
        tx_uid: &str,
        destination_url: &str,
        extra_params: &[(String, String)],
    ) -> Result<SendRsResult, BackendError>;

    fn get_send_result(
        &self,
        scope: SendRsScope<'_>,
        tx_uid: &str,
    ) -> Result<SendRsResult, BackendError>;
}

/// Progress snapshot delivered on each C-MOVE-RSP Pending.
pub struct CMovePushProgress {
    pub remaining: u16,
    pub completed: u16,
    pub failed: u16,
    pub warning: u16,
    /// Raw C-MOVE-RSP status word (0xFF00=Pending, 0x0000=Success, etc.).
    #[allow(dead_code)]
    pub status: u16,
}

/// Scope for a C-MOVE Push operation (external Move Destination).
pub struct CMovePushScope {
    pub study_uid: String,
    pub series_uid: Option<String>,
    pub sop_uid: Option<String>,
}

/// Implemented by backends that can issue a C-MOVE-RQ to an external AET
/// (source SCP delivers data to `destination_aet` directly; browser is orchestrator only).
pub trait CMovePushCapable: Send + Sync {
    fn cmove_push(
        &self,
        scope: &CMovePushScope,
        destination_aet: &str,
        on_progress: &mut dyn FnMut(CMovePushProgress),
    ) -> Result<(), BackendError>;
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

    /// Cancellable, progress-aware variant of the top-level query.
    ///
    /// The `cancel` handle carries the "Query Time-Out" deadline plus an explicit
    /// cancel flag set by the UI watchdog. Backends override this to bound their
    /// blocking reads to [`QueryCancel::remaining`] and to abort promptly when
    /// [`QueryCancel::is_cancelled`] becomes true. The default implementation
    /// ignores cancellation and simply runs to completion.
    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        _cancel: &QueryCancel,
        on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_with_progress(query, on_progress)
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
        let path = std::env::temp_dir().join(format!("{}.dcm", Uuid::new_v4()));
        obj.write_to_file(&path)
            .map_err(|e| BackendError(format!("Write temp DICOM file: {e}")))?;
        Ok(path)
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
        OpenFileOptions::new()
            .read_preamble(ReadPreamble::Auto)
            .open_file(&path)
            .map_err(|e| BackendError(e.to_string()))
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

    /// Retrieve all instances in a series as parsed DICOM objects.
    /// The default implementation calls `get_instance_object` per instance.
    /// Backends with series-level retrieval (DIMSE) override `get_series_objects` directly.
    fn get_series_objects(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let instances = self.query_instances(study_instance_uid, series_instance_uid, "")?;
        for inst in &instances {
            let obj = self.get_instance_object(
                study_instance_uid,
                series_instance_uid,
                &inst.sop_instance_uid,
                &inst.sop_class_uid,
            )?;
            on_instance(obj);
        }
        Ok(())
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
}

// ---------------------------------------------------------------------------
// Address parsing helper
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum AddressKind {
    Dimse,      // AET@host:port
    DICOMweb,   // http(s)://...
    FileSystem, // /path/...  or  C:\...
}

pub fn classify_address(addr: &str) -> AddressKind {
    let addr = addr.trim();
    if addr.starts_with("http://") || addr.starts_with("https://") {
        AddressKind::DICOMweb
    } else if addr.starts_with("dimse://") || addr.starts_with("dimses://") || addr.contains('@') {
        AddressKind::Dimse
    } else {
        AddressKind::FileSystem
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum NavigationTarget {
    BrowseRoot,
    BrowseStudy {
        study_instance_uid: String,
    },
    BrowseSeries {
        study_instance_uid: String,
        series_instance_uid: String,
    },
    ViewInstance {
        study_instance_uid: String,
        series_instance_uid: String,
        sop_instance_uid: String,
    },
    LocalBrowse {
        path: PathBuf,
    },
    LocalInstance {
        path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct ResolvedAddress {
    /// Fully-populated connection config for the backend.
    /// For ad-hoc addresses not in the saved list, defaults are filled in.
    pub connection: Connection,
    pub target: NavigationTarget,
}

pub fn looks_like_address_input(input: &str) -> bool {
    let value = input.trim();
    if value.is_empty() {
        return false;
    }

    if value.starts_with("http://")
        || value.starts_with("https://")
        || value.starts_with("dimse://")
        || value.starts_with("dimses://")
    {
        return true;
    }

    if value.contains('@') && value.contains(':') {
        return true;
    }

    // Windows drive path (C:\...)
    if value.len() > 2 {
        let bytes = value.as_bytes();
        if bytes[1] == b':' && (bytes[0] as char).is_ascii_alphabetic() {
            return true;
        }
    }

    value.starts_with("\\\\") || value.starts_with('\\') || value.starts_with('/')
}

/// Build a default `Connection` for an ad-hoc address string (no saved config).
pub fn default_connection_for_address(addr: &str) -> Connection {
    let addr = addr.trim().to_owned();
    let mut connection = match classify_address(&addr) {
        AddressKind::Dimse => {
            let (base, use_tls) = if let Some(stripped) = addr.strip_prefix("dimses://") {
                (stripped.trim_end_matches('/').to_owned(), true)
            } else if let Some(stripped) = addr.strip_prefix("dimse://") {
                (stripped.trim_end_matches('/').to_owned(), false)
            } else {
                (addr, false)
            };
            let mut cfg = DimseConfig::new(base);
            cfg.use_tls = use_tls;
            Connection::Dimse(cfg)
        }
        AddressKind::DICOMweb => Connection::DicomWeb(DicomWebConfig::new(addr)),
        AddressKind::FileSystem => Connection::FileSystem(FileSystemConfig::new(addr)),
    };
    connection.ensure_name();
    connection
}

/// Resolve an address string into a `ResolvedAddress`.
///
/// `saved` is searched first: if an entry whose `address()` matches the base
/// portion of `input` is found, its full config (including expert settings) is
/// used.  Otherwise a default config for the detected type is created.
pub fn resolve_address(input: &str, saved: &[Connection]) -> ResolvedAddress {
    let addr = input.trim();
    let mut resolved = match classify_address(addr) {
        AddressKind::DICOMweb => resolve_dicomweb(addr, saved),
        AddressKind::Dimse => resolve_dimse(addr, saved),
        AddressKind::FileSystem if addr.starts_with("dicomfile://") => {
            resolve_dicomfile(addr, saved)
        }
        AddressKind::FileSystem => resolve_filesystem(addr, saved),
    };
    // Connection names are mandatory (tab labels); ad-hoc addresses get one
    // derived from the address.
    resolved.connection.ensure_name();
    resolved
}

fn resolve_dicomweb(addr: &str, saved: &[Connection]) -> ResolvedAddress {
    let (base, nav_path) = split_base_and_navigation(addr);
    let connection = saved
        .iter()
        .find(|c| c.address() == base)
        .cloned()
        .unwrap_or_else(|| Connection::DicomWeb(DicomWebConfig::new(base)));
    ResolvedAddress {
        connection,
        target: parse_remote_navigation(nav_path),
    }
}

fn resolve_dimse(addr: &str, saved: &[Connection]) -> ResolvedAddress {
    let use_tls = addr.starts_with("dimses://");
    let stripped = addr
        .strip_prefix("dimse://")
        .or_else(|| addr.strip_prefix("dimses://"))
        .unwrap_or(addr)
        .trim_end_matches('/');
    let (base, nav_path) = split_base_and_navigation(stripped);
    let connection = saved
        .iter()
        .find(|c| c.address() == base)
        .cloned()
        .map(|mut c| {
            if use_tls && let Connection::Dimse(cfg) = &mut c {
                cfg.use_tls = true;
            }
            c
        })
        .unwrap_or_else(|| {
            let mut cfg = DimseConfig::new(base);
            cfg.use_tls = use_tls;
            Connection::Dimse(cfg)
        });
    ResolvedAddress {
        connection,
        target: parse_remote_navigation(nav_path),
    }
}

fn resolve_dicomfile(addr: &str, saved: &[Connection]) -> ResolvedAddress {
    let stripped = addr.strip_prefix("dicomfile://").unwrap_or(addr);
    let (base, nav_path) = split_base_and_navigation(stripped);
    let connection = saved
        .iter()
        .find(|c| c.address() == base)
        .cloned()
        .unwrap_or_else(|| Connection::FileSystem(FileSystemConfig::new(base)));
    ResolvedAddress {
        connection,
        target: parse_remote_navigation(nav_path),
    }
}

fn resolve_filesystem(addr: &str, saved: &[Connection]) -> ResolvedAddress {
    let path = PathBuf::from(addr);
    let is_dir = path.is_dir();
    let is_file = path.is_file();
    let slash_terminated = addr.ends_with('\\') || addr.ends_with('/');

    if is_dir || (!is_file && slash_terminated) {
        let base = path.to_string_lossy().into_owned();
        let connection = saved
            .iter()
            .find(|c| c.address() == base)
            .cloned()
            .unwrap_or_else(|| Connection::FileSystem(FileSystemConfig::new(base)));
        ResolvedAddress {
            connection,
            target: NavigationTarget::LocalBrowse { path },
        }
    } else {
        let root = path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| addr.to_owned());
        let connection = saved
            .iter()
            .find(|c| c.address() == root)
            .cloned()
            .unwrap_or_else(|| Connection::FileSystem(FileSystemConfig::new(root)));
        ResolvedAddress {
            connection,
            target: NavigationTarget::LocalInstance { path },
        }
    }
}

fn split_base_and_navigation(input: &str) -> (String, &str) {
    if let Some(idx) = find_navigation_index(input) {
        let base = input[..idx].trim_end_matches('/').to_owned();
        (base, &input[idx..])
    } else {
        (input.trim_end_matches('/').to_owned(), "")
    }
}

fn find_navigation_index(input: &str) -> Option<usize> {
    let lower = input.to_ascii_lowercase();
    let candidates = ["/study/", "/studies/", "/study", "/studies"];
    candidates
        .into_iter()
        .filter_map(|needle| lower.find(needle))
        .min()
}

fn parse_remote_navigation(path: &str) -> NavigationTarget {
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();

    if segments.is_empty() {
        return NavigationTarget::BrowseRoot;
    }

    let Some(study_idx) = segments
        .iter()
        .position(|s| s.eq_ignore_ascii_case("study") || s.eq_ignore_ascii_case("studies"))
    else {
        return NavigationTarget::BrowseRoot;
    };

    let Some(study_uid) = segments.get(study_idx + 1).copied() else {
        return NavigationTarget::BrowseRoot;
    };

    if study_uid.is_empty() {
        return NavigationTarget::BrowseRoot;
    }

    let Some(series_marker) = segments.get(study_idx + 2).copied() else {
        return NavigationTarget::BrowseStudy {
            study_instance_uid: study_uid.to_owned(),
        };
    };

    if !series_marker.eq_ignore_ascii_case("series") {
        return NavigationTarget::BrowseStudy {
            study_instance_uid: study_uid.to_owned(),
        };
    }

    let Some(series_uid) = segments.get(study_idx + 3).copied() else {
        return NavigationTarget::BrowseStudy {
            study_instance_uid: study_uid.to_owned(),
        };
    };

    let Some(instance_marker) = segments.get(study_idx + 4).copied() else {
        return NavigationTarget::BrowseSeries {
            study_instance_uid: study_uid.to_owned(),
            series_instance_uid: series_uid.to_owned(),
        };
    };

    if !instance_marker.eq_ignore_ascii_case("instance") {
        return NavigationTarget::BrowseSeries {
            study_instance_uid: study_uid.to_owned(),
            series_instance_uid: series_uid.to_owned(),
        };
    }

    let Some(sop_uid) = segments.get(study_idx + 5).copied() else {
        return NavigationTarget::BrowseSeries {
            study_instance_uid: study_uid.to_owned(),
            series_instance_uid: series_uid.to_owned(),
        };
    };

    NavigationTarget::ViewInstance {
        study_instance_uid: study_uid.to_owned(),
        series_instance_uid: series_uid.to_owned(),
        sop_instance_uid: sop_uid.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Modality classification helpers (used by all backends)
// ---------------------------------------------------------------------------

pub fn is_rtstruct(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("RTSTRUCT")
}

pub fn is_rtplan(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("RTPLAN")
}

pub fn is_rtdose(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("RTDOSE")
}

pub fn is_rtimage(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("RTIMAGE")
}

pub fn is_spatial_reg(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("REG")
}

pub fn is_segmentation(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("SEG")
}

pub fn is_structured_report(modality: &str) -> bool {
    matches!(modality.to_uppercase().as_str(), "SR" | "KO")
}

/// Key Object Selection Document (modality "KO"). A subset of the structured
/// report family that curates references to other SOP instances.
pub fn is_kos(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("KO")
}

/// Best-effort mapping of a SOP Class UID to a DICOM modality string, used as a
/// fallback label for referenced instances that are not present in the local
/// index (so their real Modality attribute is unavailable). Returns an empty
/// string for unrecognized classes.
pub fn modality_from_sop_class_uid(sop_class_uid: &str) -> &'static str {
    match sop_class_uid {
        "1.2.840.10008.5.1.4.1.1.2" | "1.2.840.10008.5.1.4.1.1.2.1" => "CT",
        "1.2.840.10008.5.1.4.1.1.4" | "1.2.840.10008.5.1.4.1.1.4.1" => "MR",
        "1.2.840.10008.5.1.4.1.1.128" | "1.2.840.10008.5.1.4.1.1.130" => "PT",
        "1.2.840.10008.5.1.4.1.1.20" => "NM",
        "1.2.840.10008.5.1.4.1.1.6.1" | "1.2.840.10008.5.1.4.1.1.6.2" => "US",
        "1.2.840.10008.5.1.4.1.1.1" => "CR",
        "1.2.840.10008.5.1.4.1.1.1.1" | "1.2.840.10008.5.1.4.1.1.1.1.1" => "DX",
        "1.2.840.10008.5.1.4.1.1.1.2" | "1.2.840.10008.5.1.4.1.1.1.2.1" => "MG",
        "1.2.840.10008.5.1.4.1.1.12.1" | "1.2.840.10008.5.1.4.1.1.12.1.1" => "XA",
        "1.2.840.10008.5.1.4.1.1.12.2" | "1.2.840.10008.5.1.4.1.1.12.2.1" => "RF",
        "1.2.840.10008.5.1.4.1.1.7" => "SC",
        "1.2.840.10008.5.1.4.1.1.481.3" => "RTSTRUCT",
        "1.2.840.10008.5.1.4.1.1.481.5" => "RTPLAN",
        "1.2.840.10008.5.1.4.1.1.481.2" => "RTDOSE",
        "1.2.840.10008.5.1.4.1.1.481.1" => "RTIMAGE",
        "1.2.840.10008.5.1.4.1.1.66.4" => "SEG",
        "1.2.840.10008.5.1.4.1.1.66.1" | "1.2.840.10008.5.1.4.1.1.66.3" => "REG",
        "1.2.840.10008.5.1.4.1.1.88.59" => "KO",
        "1.2.840.10008.5.1.4.1.1.11.1" => "PR",
        uid if uid.starts_with("1.2.840.10008.5.1.4.1.1.88.") => "SR",
        _ => "",
    }
}

/// Returns true for modalities that produce spatial image data
/// (i.e. where ImagePositionPatient / Rows / Columns are meaningful).
pub fn is_image_modality(modality: &str) -> bool {
    matches!(
        modality.to_uppercase().as_str(),
        "CT" | "MR"
            | "PT"
            | "NM"
            | "CR"
            | "DX"
            | "XR"
            | "RG"
            | "RF"
            | "MG"
            | "US"
            | "OT"
            | "SC"
            | "XA"
            | "XRF"
            | "ES"
            | "OP"
            | "CBCT"
            | "PX"
            | "IO"
    )
}

/// The parameter an imaging series' instances are ordered (and labelled) by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceSort {
    /// ImagePositionPatient z-position (the slice position).
    ImagePosition,
    /// Instance Number.
    InstanceNumber,
    /// SOP Instance UID.
    SopInstanceUid,
}

/// Extract the z-component (third value) of ImagePositionPatient (0020,0032)
/// from an instance's attributes, if present and parseable. The value is stored
/// as the DICOM multi-value string "x\y\z"; the z position is the third element.
fn image_position_z(inst: &Instance) -> Option<f64> {
    image_position_z_str(inst)?.parse::<f64>().ok()
}

/// The raw z-component string of ImagePositionPatient (0020,0032) for display,
/// if present (see [`image_position_z`] for the format). Kept as the original
/// string so the value shown matches the file exactly, without float rounding.
pub fn image_position_z_str(inst: &Instance) -> Option<String> {
    let ipp = inst.attributes.iter().find(|a| a.tag == "(0020,0032)")?;
    let z = ipp.value.split('\\').nth(2)?.trim();
    (!z.is_empty()).then(|| z.to_owned())
}

/// Decide which parameter the instances of a series should be ordered by.
///
/// Priority (see the module-level ordering rules):
/// 1. [`InstanceSort::ImagePosition`] – image modality with a z-position on
///    every instance.
/// 2. [`InstanceSort::InstanceNumber`] – every instance has a numeric Instance
///    Number.
/// 3. [`InstanceSort::SopInstanceUid`] – fallback.
pub fn instance_sort_key(modality: &str, instances: &[Instance]) -> InstanceSort {
    if is_image_modality(modality)
        && !instances.is_empty()
        && instances.iter().all(|i| image_position_z(i).is_some())
    {
        InstanceSort::ImagePosition
    } else if !instances.is_empty()
        && instances
            .iter()
            .all(|i| i.instance_number.trim().parse::<i64>().is_ok())
    {
        InstanceSort::InstanceNumber
    } else {
        InstanceSort::SopInstanceUid
    }
}

/// Order the instances of an imaging series for display in the tree, by the
/// parameter chosen by [`instance_sort_key`]. SOP Instance UID is used as a
/// stable tie-breaker within each ordering.
///
/// Only applied to image modalities (see [`is_image_modality`]); other series
/// (e.g. RTSTRUCT/RTPLAN) keep the order the backend returned them in.
pub fn sort_instances(instances: &mut [Instance], modality: &str) {
    if !is_image_modality(modality) {
        return;
    }
    match instance_sort_key(modality, instances) {
        InstanceSort::ImagePosition => instances.sort_by(|a, b| {
            image_position_z(a)
                .partial_cmp(&image_position_z(b))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.sop_instance_uid.cmp(&b.sop_instance_uid))
        }),
        InstanceSort::InstanceNumber => instances.sort_by(|a, b| {
            let na = a.instance_number.trim().parse::<i64>().unwrap_or(i64::MAX);
            let nb = b.instance_number.trim().parse::<i64>().unwrap_or(i64::MAX);
            na.cmp(&nb)
                .then_with(|| a.sop_instance_uid.cmp(&b.sop_instance_uid))
        }),
        InstanceSort::SopInstanceUid => {
            instances.sort_by(|a, b| a.sop_instance_uid.cmp(&b.sop_instance_uid))
        }
    }
}

/// Run a connectivity check (C-ECHO for DIMSE, a probe request for the others)
/// for any configured connection, returning a human-readable success message or
/// error. Dispatches to the per-transport `echo` in each backend submodule.
pub fn echo_connection(conn: &Connection) -> Result<String, String> {
    match conn {
        Connection::Dimse(cfg) => dimse::echo(cfg).map(|_| "C-ECHO OK".to_owned()),
        Connection::DicomWeb(cfg) => dicomweb::echo(cfg),
        Connection::Fhir(cfg) => fhir::echo(cfg),
        Connection::FileSystem(cfg) => filesystem::echo(cfg),
    }
}
