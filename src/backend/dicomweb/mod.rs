//! DICOMweb backend using QIDO-RS for queries and WADO-RS for retrieval.

mod delete;
pub(crate) mod http;
mod json;
mod json_instance;
mod store_gate;

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use dicom_object::{DefaultDicomObject, OpenFileOptions, file::ReadPreamble};
use log::{debug, error, info, warn};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::Value;

use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, QueryCancel,
    RetrieveOutcome, RetrieveRef, SendRsCapable, SendRsResult, SendRsScope, Series, Study,
    StudyQuery, StudyQueryObserver, is_image_modality, is_rtdose, is_rtplan, is_rtstruct,
    parse_send_result,
};
use crate::backend::delta::{DeltaOutcome, DeltaProbe, ProbeState};
use crate::backend::watch::{ChangeBatch, ChangeFeed, ChangedScope, PollOutcome};
use crate::config::{DicomWebConfig, InstanceEncoding};
use http::{
    HttpAuth, build_http_client, https_mismatch_hint, is_transient_request_error,
    reqwest_error_chain,
};
use json::{collect_attributes, first_multipart_body, get_tag_str, multipart_parts};
use json_instance::{BulkPart, BulkRef, BulkValue};
use store_gate::StoreGate;

// ---------------------------------------------------------------------------
// OPTIONS / Capabilities (PS3.18 §8.9 / Annex H)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct ServiceCapabilities {
    #[allow(dead_code)]
    #[serde(default)]
    pub description: String,
    #[serde(rename = "mimeTypes", default)]
    pub mime_types: Vec<String>,
    #[serde(rename = "queryParameters", default)]
    pub query_parameters: Vec<String>,
    /// Accepted values of the `level` parameter (private extension).
    ///
    /// `queryParameters` can only say a parameter exists, not which values it
    /// takes, so a client that needs a particular collapse level has to check
    /// here. Absent on a server that predates it.
    #[serde(default)]
    pub levels: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResourceCapabilities {
    #[serde(rename = "QIDO-RS")]
    pub qido_rs: Option<ServiceCapabilities>,
    #[serde(rename = "WADO-RS")]
    pub wado_rs: Option<ServiceCapabilities>,
    #[serde(rename = "STOW-RS")]
    pub stow_rs: Option<ServiceCapabilities>,
    #[serde(rename = "SEND-RS")]
    pub send_rs: Option<ServiceCapabilities>,
    /// Private extension: the archive change feed (dicom-gateway plan 16).
    #[serde(rename = "CHANGES-RS")]
    pub changes_rs: Option<ServiceCapabilities>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CapabilitiesBody {
    pub studies: Option<ResourceCapabilities>,
    /// Present only when the server serves a change feed. Its absence *is* the
    /// feature flag — serde ignores unknown keys, so this stays compatible in
    /// both directions with servers on either side of the change.
    pub changes: Option<ResourceCapabilities>,
}

#[derive(Debug, Clone)]
pub struct CapabilitiesResult {
    pub allow_header: Option<String>,
    pub body: Option<CapabilitiesBody>,
    pub status: u16,
}

pub struct DicomwebBackend {
    base_url: String,
    client: Client,
    /// Retained so a STOW-RS retry can be issued on a freshly built client —
    /// see [`DicomwebBackend::stow_rs`].
    auth: HttpAuth,
    /// Keeps large uploads off the wire while anything else is on it.
    store_gate: StoreGate,
    /// Change-feed discovery result; see [`feed_state`] (plan-41 §4).
    feed_state: AtomicU8,
    /// Which [`FeedLevel`] discovery settled on. Only meaningful once
    /// `feed_state` is `ENABLED`.
    feed_level: AtomicU8,
    /// How instances travel on retrieve and store (plan-49).
    encoding: InstanceEncoding,
}

/// States of `DicomwebBackend::feed_state`.
///
/// An `AtomicU8` rather than a `OnceLock<bool>` because the disabled state is
/// also reached *after* a successful discovery, when the advertised endpoint
/// turns out not to work (plan-41 §4.2).
mod feed_state {
    pub const UNKNOWN: u8 = 0;
    pub const ENABLED: u8 = 1;
    pub const DISABLED: u8 = 2;
}

/// The collapse level this client asks the feed for.
///
/// Only ever the coarsest thing the tree needs and the finest the server
/// offers — never `instance`, which would mean paging through one row per
/// stored instance to learn where to put a marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedLevel {
    /// Which patients changed. The fallback: a gateway that predates
    /// `level=series`, or one that does not advertise its accepted levels.
    Patient = 0,
    /// Which (patient, study, series) changed — enough to mark the tree where
    /// it actually moved.
    Series = 1,
}

impl FeedLevel {
    fn as_str(self) -> &'static str {
        match self {
            FeedLevel::Patient => "patient",
            FeedLevel::Series => "series",
        }
    }

    fn from_u8(v: u8) -> Self {
        if v == FeedLevel::Series as u8 {
            FeedLevel::Series
        } else {
            FeedLevel::Patient
        }
    }
}

/// The finest level this client can use against a server advertising `caps`.
///
/// Feature-tested, never version-tested. `levels` enumerates accepted values of
/// the `level` parameter; a server that omits it (it predates the field) still
/// gets `patient`, which has been accepted for as long as `level` has existed.
/// A server that does not advertise `level` at all has no usable feed: polling
/// the raw instance log is the cost the collapse exists to avoid.
fn feed_level(caps: &ServiceCapabilities) -> Option<FeedLevel> {
    if !caps.query_parameters.iter().any(|p| p == "level") {
        return None;
    }
    if caps.levels.iter().any(|l| l == "series") {
        return Some(FeedLevel::Series);
    }
    if caps.levels.is_empty() || caps.levels.iter().any(|l| l == "patient") {
        return Some(FeedLevel::Patient);
    }
    None
}

impl DicomwebBackend {
    pub fn new(config: DicomWebConfig) -> Self {
        let auth = HttpAuth::from(&config);
        let client = build_http_client(Duration::from_secs(30), &auth);

        Self {
            base_url: config.address.trim_end_matches('/').to_owned(),
            client,
            auth,
            store_gate: StoreGate::new(),
            feed_state: AtomicU8::new(feed_state::UNKNOWN),
            feed_level: AtomicU8::new(FeedLevel::Patient as u8),
            encoding: config.instance_encoding,
        }
    }

    fn endpoint(&self, suffix: &str) -> String {
        if suffix.is_empty() {
            self.base_url.clone()
        } else {
            format!("{}/{}", self.base_url, suffix.trim_start_matches('/'))
        }
    }

    /// Issue a QIDO-RS query. Each request is bounded by the HTTP client's own
    /// request timeout — not by the UI's query check-in interval, which only
    /// governs when the user is *asked* whether to keep waiting.
    fn send_json_query(
        &self,
        suffix: &str,
        params: &[(String, String)],
    ) -> Result<Vec<Value>, BackendError> {
        let url = self.endpoint(suffix);
        let mut request_url = reqwest::Url::parse(&url)
            .map_err(|e| BackendError(format!("Invalid DICOMweb URL {url}: {e}")))?;
        {
            let mut query = request_url.query_pairs_mut();
            for (key, value) in params {
                query.append_pair(key, value);
            }
        }
        debug!("QIDO-RS GET {request_url}");
        let request = self.client.get(request_url.clone());
        let resp = request.send().map_err(|e| {
            error!("QIDO-RS request failed for {request_url}: {e}");
            BackendError(format!(
                "DICOMweb request failed for {url}: {e}{}",
                https_mismatch_hint(&url, &e)
            ))
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            error!("QIDO-RS HTTP {status} for {request_url}: {body}");
            return Err(BackendError(format!(
                "DICOMweb request failed for {url}: HTTP {status} {body}"
            )));
        }

        let results = resp.json::<Vec<Value>>().map_err(|e| {
            error!("QIDO-RS invalid JSON from {request_url}: {e}");
            BackendError(format!("Invalid DICOMweb JSON response for {url}: {e}"))
        })?;
        debug!("QIDO-RS {request_url} → {} results", results.len());
        Ok(results)
    }

    /// Shared QIDO-RS study query for both the plain and cancellable entry
    /// points. The cancel flag is checked before every request so a query the
    /// user stopped unwinds at the next page boundary.
    fn query_studies_impl(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
    ) -> Result<Vec<Patient>, BackendError> {
        debug!("QIDO-RS query_studies: {}", self.base_url);
        let mut common_params: Vec<(String, String)> = Vec::new();
        if let Some(v) = query.date_range() {
            common_params.push(("StudyDate".to_owned(), v));
        }
        if let Some(v) = &query.modality {
            common_params.push(("ModalitiesInStudy".to_owned(), v.clone()));
        }
        if let Some(v) = &query.accession_number {
            common_params.push(("AccessionNumber".to_owned(), v.clone()));
        }
        if let Some(v) = &query.study_description {
            common_params.push(("StudyDescription".to_owned(), v.clone()));
        }

        let name_term = query
            .patient_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let id_term = query
            .patient_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        // Some servers do not support combining PatientName and PatientID as
        // an AND query for broad searches, so run them as separate calls.
        let query_terms: Vec<(String, String)> = match (name_term, id_term) {
            (Some(name), Some(id)) => vec![
                ("PatientName".to_owned(), name),
                ("PatientID".to_owned(), id),
            ],
            (Some(term), None) => vec![
                ("PatientName".to_owned(), term.clone()),
                ("PatientID".to_owned(), term),
            ],
            (None, Some(id)) => vec![("PatientID".to_owned(), id)],
            (None, None) => Vec::new(),
        };

        let mut datasets: Vec<Value> = Vec::new();
        let mut seen_study_uids: HashSet<String> = HashSet::new();

        if query_terms.is_empty() {
            cancel.check()?;
            datasets = self.send_json_query("studies", &common_params)?;
        } else {
            for (key, value) in query_terms {
                cancel.check()?;
                let mut params = common_params.clone();
                params.push((key, value));

                let first_new = datasets.len();
                for ds in self.send_json_query("studies", &params)? {
                    let study_uid = get_tag_str(&ds, "0020000D");
                    if study_uid.is_empty() || seen_study_uids.insert(study_uid) {
                        datasets.push(ds);
                    }
                }
                // A name+ID search is two requests; show the first one's
                // answer while the second runs (plan-45 §3.7).
                observer.partial(group_study_datasets(&datasets[first_new..]));
            }
        }

        let patients = group_study_datasets(&datasets);
        info!("QIDO-RS query_studies: {} patient(s) found", patients.len());
        Ok(patients)
    }
}

/// Group STUDY-level QIDO-RS results into patients — by Patient ID, or by name
/// when the ID is empty.
fn group_study_datasets(datasets: &[Value]) -> Vec<Patient> {
    let mut grouped: BTreeMap<String, Patient> = BTreeMap::new();

    for ds in datasets {
        let patient_id = get_tag_str(ds, "00100020");
        let patient_name = get_tag_str(ds, "00100010");
        let birth_date = get_tag_str(ds, "00100030");
        let sex = get_tag_str(ds, "00100040");

        let study = Study {
            study_instance_uid: get_tag_str(ds, "0020000D"),
            study_date: get_tag_str(ds, "00080020"),
            study_description: get_tag_str(ds, "00081030"),
            accession_number: get_tag_str(ds, "00080050"),
            series: Vec::new(),
            attributes: collect_attributes(ds),
            load_state: LoadState::NotLoaded,
        };

        let key = if patient_id.is_empty() {
            patient_name.clone()
        } else {
            patient_id.clone()
        };

        grouped
            .entry(key)
            .and_modify(|p| p.studies.push(study.clone()))
            .or_insert_with(|| Patient {
                patient_id: patient_id.clone(),
                patient_name: patient_name.clone(),
                birth_date: birth_date.clone(),
                sex: sex.clone(),
                studies: vec![study],
                attributes: vec![
                    DicomAttribute::new("(0010,0010)", "Patient Name", &patient_name),
                    DicomAttribute::new("(0010,0020)", "Patient ID", &patient_id),
                    DicomAttribute::new("(0010,0030)", "Patient Birth Date", &birth_date),
                    DicomAttribute::new("(0010,0040)", "Patient Sex", &sex),
                ],
            });
    }

    grouped.into_values().collect()
}

/// Test reachability of a DICOMWeb endpoint.
///
/// Tries `OPTIONS` first (PS3.18 §8.9), then `GET {base}/health`, then `HEAD`
/// on the base URL as a last resort.
/// Returns `Ok(description)` or `Err(message)`.
pub fn echo(config: &DicomWebConfig) -> Result<String, String> {
    let base = config.address.trim_end_matches('/');
    let client = build_http_client(Duration::from_secs(10), &HttpAuth::from(config));

    // 1. Try OPTIONS on the base URL (DICOMweb capabilities probe).
    if let Ok(resp) = client
        .request(reqwest::Method::OPTIONS, base)
        .header("Accept", "application/dicom+json")
        .send()
    {
        let status = resp.status().as_u16();
        if status < 500 {
            return Ok(format!("OPTIONS -> HTTP {status}"));
        }
    }

    // 2. Try a known health path.
    let health_url = format!("{base}/health");
    if let Ok(resp) = client.get(&health_url).send()
        && resp.status().is_success()
    {
        return Ok(format!("GET /health -> HTTP {}", resp.status().as_u16()));
    }

    // 3. Fall back to HEAD on the base URL.
    match client.head(base).send() {
        Ok(resp) if resp.status().as_u16() < 500 => {
            Ok(format!("HEAD -> HTTP {}", resp.status().as_u16()))
        }
        Ok(resp) => Err(format!("HEAD -> HTTP {}", resp.status().as_u16())),
        Err(e) => {
            let detail = reqwest_error_chain(&e);
            let hint = https_mismatch_hint(base, &e);
            warn!("DICOMweb echo failed for {base}: {detail}");
            Err(format!("Connection failed: {detail}{hint}"))
        }
    }
}

/// Send an HTTP OPTIONS request (PS3.18 §8.9) to the DICOMWeb base URL.
///
/// Sends `Accept: application/dicom+json` so compliant servers return the
/// Annex H capabilities body. Falls back gracefully when the body is absent
/// or not parseable — the `Allow` header alone is still returned.
pub fn query_capabilities(config: &DicomWebConfig) -> Result<CapabilitiesResult, String> {
    let base = config.address.trim_end_matches('/');
    let client = build_http_client(Duration::from_secs(10), &HttpAuth::from(config));
    let resp = client
        .request(reqwest::Method::OPTIONS, base)
        .header("Accept", "application/dicom+json")
        .send()
        .map_err(|e| format!("OPTIONS request failed: {}", reqwest_error_chain(&e)))?;
    let status = resp.status().as_u16();
    let allow_header = resp
        .headers()
        .get(reqwest::header::ALLOW)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp.json::<CapabilitiesBody>().ok();
    Ok(CapabilitiesResult {
        allow_header,
        body,
        status,
    })
}

// ---------------------------------------------------------------------------
// Change feed (plan-41)
// ---------------------------------------------------------------------------

/// One `(patient, study, series)` the feed reported at `level=series`.
#[derive(Debug, Deserialize)]
struct ChangedSeriesEntry {
    #[serde(default)]
    patient_id: String,
    #[serde(default)]
    study_instance_uid: String,
    #[serde(default)]
    series_instance_uid: String,
}

/// `GET {base}/changes?level=patient|series` — dicom-gateway plan 16 §4.2 and
/// its `level=series` addendum. One struct for both: the level asked for
/// decides which of the two arrays the server fills in.
#[derive(Debug, Deserialize)]
struct ChangesResponse {
    #[serde(default)]
    patients: Vec<String>,
    #[serde(default)]
    series: Vec<ChangedSeriesEntry>,
    #[serde(default)]
    last: u64,
    /// Missing means complete. Defaulting to `false` would make a server that
    /// omits it look permanently backlogged and be polled in a tight loop.
    #[serde(default = "bool_true")]
    done: bool,
    #[serde(default)]
    truncated: bool,
}

fn bool_true() -> bool {
    true
}

/// The feed reports a coordinate its entry did not name as the empty string
/// (a study-scoped deletion has no series UID). `None` says the same thing in
/// the shape the rest of the app expects.
fn non_empty(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}

impl DicomwebBackend {
    /// Ask the capabilities document whether this server serves a usable change
    /// feed, and remember the answer for the life of the backend.
    ///
    /// Feature-tested, not version-tested: the poller needs `level=patient`
    /// (polling the raw instance log would mean paginating thousands of entries
    /// to learn which patients changed), so the advertised `queryParameters`
    /// must include `level`.
    fn discover_change_feed(&self) -> bool {
        let level = match self
            .client
            .request(reqwest::Method::OPTIONS, &self.base_url)
            .header("Accept", "application/dicom+json")
            .send()
        {
            Ok(resp) => resp
                .json::<CapabilitiesBody>()
                .ok()
                .and_then(|b| b.changes)
                .and_then(|c| c.changes_rs)
                .and_then(|s| feed_level(&s)),
            Err(e) => {
                // No speculative request to /changes as a fallback: a server
                // whose capabilities cannot be read is exactly the one most
                // likely to answer a guess confusingly.
                debug!(
                    "change feed: capabilities unreadable for {}: {}",
                    self.base_url,
                    reqwest_error_chain(&e)
                );
                None
            }
        };

        match level {
            Some(level) => {
                self.feed_level
                    .store(level as u8, std::sync::atomic::Ordering::Relaxed);
                self.feed_state
                    .store(feed_state::ENABLED, Ordering::Relaxed);
                info!(
                    "change feed: available at {}/changes at {} level",
                    self.base_url,
                    level.as_str()
                );
                true
            }
            None => {
                self.feed_state
                    .store(feed_state::DISABLED, Ordering::Relaxed);
                debug!("change feed: not advertised by {}", self.base_url);
                false
            }
        }
    }

    /// Give up on the feed permanently and say why once.
    fn disable_feed(&self, reason: &str) {
        if self
            .feed_state
            .swap(feed_state::DISABLED, Ordering::Relaxed)
            != feed_state::DISABLED
        {
            warn!("change feed: disabled for {} — {reason}", self.base_url);
        }
    }
}

impl ChangeFeed for DicomwebBackend {
    fn poll_changes(&self, since: Option<u64>) -> Result<PollOutcome, BackendError> {
        match self.feed_state.load(Ordering::Relaxed) {
            feed_state::DISABLED => return Ok(PollOutcome::Unsupported),
            feed_state::UNKNOWN if !self.discover_change_feed() => {
                return Ok(PollOutcome::Unsupported);
            }
            _ => {}
        }

        let level = FeedLevel::from_u8(self.feed_level.load(Ordering::Relaxed));
        let url = self.endpoint("changes");
        let mut request_url = reqwest::Url::parse(&url)
            .map_err(|e| BackendError(format!("Invalid change feed URL {url}: {e}")))?;
        {
            let mut q = request_url.query_pairs_mut();
            q.append_pair("level", level.as_str());
            if let Some(s) = since {
                q.append_pair("since", &s.to_string());
            }
        }

        let resp = self.client.get(request_url).send().map_err(|e| {
            // Transient: keep the cursor and retry on the next interval.
            BackendError(format!(
                "change feed request failed: {}",
                reqwest_error_chain(&e)
            ))
        })?;

        let status = resp.status();
        if !status.is_success() {
            // The server advertised the feed. These two say it will not serve
            // it to us, so retrying forever is pointless.
            if matches!(status.as_u16(), 404 | 501) {
                self.disable_feed("advertised but not served (server bug)");
                return Ok(PollOutcome::Unsupported);
            }
            if matches!(status.as_u16(), 401 | 403) {
                self.disable_feed("endpoint is restricted although queries work");
                return Ok(PollOutcome::Unsupported);
            }
            return Err(BackendError(format!("change feed returned HTTP {status}")));
        }

        let body: ChangesResponse = resp
            .json()
            .map_err(|e| BackendError(format!("change feed response not JSON: {e}")))?;

        // At `patient` level the server fills `patients`; at `series` level it
        // fills `series`. Reading whichever is populated rather than branching
        // on the requested level means a server that answered at a coarser
        // level than asked is still understood.
        let mut scopes: Vec<ChangedScope> = body
            .series
            .into_iter()
            .map(|e| ChangedScope {
                patient_id: e.patient_id,
                study_instance_uid: non_empty(e.study_instance_uid),
                series_instance_uid: non_empty(e.series_instance_uid),
            })
            .collect();
        scopes.extend(body.patients.into_iter().map(ChangedScope::patient));

        Ok(PollOutcome::Batch(ChangeBatch {
            last: body.last,
            scopes,
            done: body.done,
            truncated: body.truncated,
        }))
    }
}

/// Pages of `CHANGES-RS` a single probe will replay before giving up.
///
/// A probe runs on the connect path with the user waiting, so a backlog that
/// needs more than this is not worth replaying page by page — the full sweep
/// that `Unknown` triggers is the cheaper answer at that point.
const MAX_PROBE_PAGES: usize = 20;

impl DeltaProbe for DicomwebBackend {
    /// Replay the change feed from the stored cursor (plan-46 §4.4.1).
    ///
    /// **Ask the capabilities document; never probe speculatively.** Where
    /// `CHANGES-RS` is not advertised — Orthanc, the cloud services, every
    /// archive we do not recognise, which is the common case — this returns
    /// `Unknown` *without issuing a request* and the connect is a full QIDO
    /// sweep under a painted tree. Nothing in the standard answers this
    /// question: QIDO-RS defines no resource above Studies and PS3.18 reports
    /// no modification times, so there is nothing else to fall back to.
    fn probe(&self, since: &ProbeState) -> DeltaOutcome {
        // `poll_changes` discovers the feed on its first call; asking here
        // first keeps a server with no feed from being sent anything at all.
        match self.feed_state.load(Ordering::Relaxed) {
            feed_state::DISABLED => return DeltaOutcome::Unknown("no delta capability"),
            feed_state::UNKNOWN if !self.discover_change_feed() => {
                return DeltaOutcome::Unknown("no delta capability");
            }
            _ => {}
        }
        // Without a cursor there is no "since" to replay from, and
        // `poll_changes(None)` deliberately reports nothing while establishing
        // one. Treating that as "nothing changed" would be exactly the silent
        // wrong answer of plan-46 §9.2.
        let Some(mut cursor) = since.feed_cursor else {
            return DeltaOutcome::Unknown("no stored feed cursor");
        };

        let mut scopes: Vec<ChangedScope> = Vec::new();
        for _ in 0..MAX_PROBE_PAGES {
            match self.poll_changes(Some(cursor)) {
                Ok(PollOutcome::Unsupported) => {
                    return DeltaOutcome::Unknown("no delta capability");
                }
                // Truncation means "no per-patient claim can be trusted"; it
                // must never be mistaken for an empty delta.
                Ok(PollOutcome::Batch(b)) if b.truncated => {
                    return DeltaOutcome::Unknown("change feed truncated");
                }
                Ok(PollOutcome::Batch(b)) => {
                    cursor = b.last;
                    scopes.extend(b.scopes);
                    if b.done {
                        let probe = ProbeState {
                            feed_cursor: Some(cursor),
                            ..since.clone()
                        };
                        scopes.dedup();
                        return if scopes.is_empty() {
                            DeltaOutcome::UpToDate { probe }
                        } else {
                            DeltaOutcome::Scoped { scopes, probe }
                        };
                    }
                }
                Err(e) => {
                    debug!("delta probe: {} feed unreachable: {e}", self.base_url);
                    return DeltaOutcome::Unknown("change feed unreachable");
                }
            }
        }
        DeltaOutcome::Unknown("change feed backlog too long")
    }
}

impl DicomBackend for DicomwebBackend {
    fn name(&self) -> &str {
        &self.base_url
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_impl(query, &QueryCancel::none(), &mut ())
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_impl(query, cancel, observer)
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        debug!("QIDO-RS query_series: study={study_instance_uid}");
        let suffix = format!("studies/{study_instance_uid}/series");
        // SeriesDate/SeriesTime are not QIDO-RS default return attributes, so
        // request them explicitly or spec-compliant servers omit them.
        let params: Vec<(String, String)> = [
            ("includefield", "00080021"), // SeriesDate
            ("includefield", "00080031"), // SeriesTime
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let datasets = self.send_json_query(&suffix, &params)?;
        info!(
            "QIDO-RS query_series: {} series found for study={study_instance_uid}",
            datasets.len()
        );
        Ok(datasets
            .into_iter()
            .map(|ds| Series {
                series_instance_uid: get_tag_str(&ds, "0020000E"),
                series_number: get_tag_str(&ds, "00200011"),
                modality: get_tag_str(&ds, "00080060"),
                series_description: get_tag_str(&ds, "0008103E"),
                series_date: get_tag_str(&ds, "00080021"),
                series_time: get_tag_str(&ds, "00080031"),
                instances: Vec::new(),
                attributes: collect_attributes(&ds),
                number_of_series_related_instances: get_tag_str(&ds, "00201209")
                    .trim()
                    .parse::<usize>()
                    .ok(),
                load_state: LoadState::NotLoaded,
            })
            .collect())
    }

    fn query_instances(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        debug!(
            "QIDO-RS query_instances: study={study_instance_uid} series={series_instance_uid} modality={modality}"
        );
        let suffix = format!("studies/{study_instance_uid}/series/{series_instance_uid}/instances");
        let mut fields: Vec<(&str, &str)> = Vec::new();
        if is_rtstruct(modality) {
            fields.extend([
                ("includefield", "30060002"), // StructureSetLabel
                ("includefield", "30060004"), // StructureSetName
                ("includefield", "30060008"), // StructureSetDate
                ("includefield", "30060009"), // StructureSetTime
            ]);
        }
        if is_rtplan(modality) {
            fields.extend([
                ("includefield", "300A0002"), // RTPlanLabel
                ("includefield", "300A0003"), // RTPlanName
                ("includefield", "300A0004"), // RTPlanDescription
                ("includefield", "300A0006"), // RTPlanDate
                ("includefield", "300A0007"), // RTPlanTime
                ("includefield", "300A000A"), // PlanIntent
                ("includefield", "30100077"), // TreatmentSite
            ]);
        }
        if is_rtdose(modality) {
            fields.extend([
                ("includefield", "00080023"), // ContentDate
                ("includefield", "00080033"), // ContentTime
                ("includefield", "30040004"), // DoseType
                ("includefield", "30040006"), // DoseComment
                ("includefield", "3004000A"), // DoseSummationType
            ]);
        }
        if is_image_modality(modality) {
            fields.extend([
                ("includefield", "00200032"), // ImagePositionPatient
                ("includefield", "00280010"), // Rows
                ("includefield", "00280011"), // Columns
            ]);
        }
        let params: Vec<(String, String)> = fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let datasets = self.send_json_query(&suffix, &params)?;
        info!(
            "QIDO-RS query_instances: {} instances found for series={series_instance_uid}",
            datasets.len()
        );
        Ok(datasets
            .into_iter()
            .map(|ds| Instance {
                sop_instance_uid: get_tag_str(&ds, "00080018"),
                sop_class_uid: get_tag_str(&ds, "00080016"),
                instance_number: get_tag_str(&ds, "00200013"),
                attributes: collect_attributes(&ds),
            })
            .collect())
    }

    fn get_instance_object(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        _sop_class_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        debug!("WADO-RS get_instance: sop={sop_instance_uid}");
        self.fetch_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            None,
        )
    }

    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        _sop_class_uid: &str,
        stop_tag: dicom_core::Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        debug!("WADO-RS get_instance_until: sop={sop_instance_uid} stop={stop_tag}");
        self.fetch_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            Some(stop_tag),
        )
    }

    /// Bounded HTTP fan-out. This used to spawn one thread per instance with no
    /// ceiling at all — a 500-slice series meant 500 live threads and 500
    /// simultaneous requests at the server. The shared batch engine caps it
    /// (plan-32 §3.3).
    fn retrieve_parallelism(&self) -> usize {
        WADO_RETRIEVE_PARALLELISM
    }

    fn get_instance_objects(
        &self,
        items: &[RetrieveRef],
        stop_tag: Option<dicom_core::Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        let t_total = std::time::Instant::now();
        let workers = self.retrieve_parallelism();
        debug!(
            "WADO-RS batch: {} instance(s), {workers} parallel request(s)",
            items.len()
        );

        let mut received = 0usize;
        let mut failed = 0usize;
        // A server that refuses the configured encoding before a single
        // instance got through will refuse the rest too: stop requesting and
        // fail the whole batch with that reason, rather than firing (and
        // logging) one doomed request per instance while the UI spins.
        // After a success a refusal is per-instance (e.g. one that cannot be
        // transcoded), so the batch carries on.
        let any_ok = AtomicBool::new(false);
        let refused: OnceLock<BackendError> = OnceLock::new();
        crate::backend::run_batch(
            items,
            workers,
            |item| {
                if let Some(e) = refused.get() {
                    return Err(e.clone());
                }
                // Bulk fetches of one instance run sequentially in here: the
                // batch engine already bounds the fan-out, and nesting another
                // pool would multiply it.
                let result = self.fetch_instance_object(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    stop_tag,
                );
                match &result {
                    Ok(_) => any_ok.store(true, Ordering::Relaxed),
                    Err(e) if is_encoding_refusal(e) && !any_ok.load(Ordering::Relaxed) => {
                        let _ = refused.set(e.clone());
                    }
                    Err(_) => {}
                }
                result
            },
            &mut |out| {
                match &out.object {
                    Ok(_) => received += 1,
                    Err(e) => {
                        failed += 1;
                        error!("WADO-RS instance {} fetch failed: {e}", out.item.sop_uid);
                    }
                }
                on_instance(out);
            },
        );

        info!(
            "WADO-RS batch DONE: {received}/{} instances ({failed} failed), {workers} parallel, total={:.0}ms",
            items.len(),
            t_total.elapsed().as_secs_f64() * 1000.0,
        );
        match refused.into_inner() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        info!("STOW-RS store_instance: {}", file_path.display());
        let payload = match self.encoding {
            InstanceEncoding::Part10 => StowPayload::part10(
                std::fs::read(file_path)
                    .map_err(|e| BackendError(format!("STOW-RS: read file: {e}")))?,
            ),
            InstanceEncoding::Json => {
                let obj = OpenFileOptions::new()
                    .read_preamble(ReadPreamble::Auto)
                    .open_file(file_path)
                    .map_err(|e| BackendError(format!("STOW-RS: parse file: {e}")))?;
                StowPayload::json(&obj)?
            }
        };
        self.stow_rs(payload)
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        let sop = obj
            .meta()
            .media_storage_sop_instance_uid()
            .trim()
            .to_owned();
        info!("STOW-RS store_instance_object: sop={sop}");
        let payload = match self.encoding {
            InstanceEncoding::Part10 => {
                let mut file_bytes: Vec<u8> = Vec::new();
                obj.write_all(&mut file_bytes)
                    .map_err(|e| BackendError(format!("STOW-RS: serialize object: {e}")))?;
                StowPayload::part10(file_bytes)
            }
            InstanceEncoding::Json => StowPayload::json(obj)?,
        };
        self.stow_rs(payload)
    }

    fn as_send_rs_capable(&self) -> Option<&dyn SendRsCapable> {
        Some(self)
    }
}

/// Backoff before re-POSTing a STOW-RS request that failed at the transport
/// level. Deliberately short: the usual cause is a receiver that stalled under
/// the parallel store load and recovers within a second or two.
/// Concurrent WADO-RS instance requests per batch. Bounded so a large series
/// neither oversubscribes the machine with threads nor buries the server under
/// one request per slice; the previous code had no ceiling at all.
pub(crate) const WADO_RETRIEVE_PARALLELISM: usize = 8;

/// Opens the hint `DicomwebBackend::encoding_hint` appends to a 406/415.
const ENCODING_REFUSED: &str = " — the server refused";

/// Whether `e` is the server refusing the connection's instance encoding.
fn is_encoding_refusal(e: &BackendError) -> bool {
    e.0.contains(ENCODING_REFUSED)
}

const STOW_RETRY_DELAYS_MS: &[u64] = &[500, 2_000];

/// A STOW-RS request body, built once per instance and re-sent unchanged by
/// every retry (`Bytes` clones share the buffer).
struct StowPayload {
    content_type: String,
    body: bytes::Bytes,
}

impl StowPayload {
    /// One Part-10 part.
    fn part10(file_bytes: Vec<u8>) -> Self {
        let boundary = format!("dicom_{}", uuid::Uuid::new_v4().simple());
        let mut body: Vec<u8> = Vec::with_capacity(file_bytes.len() + 128);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/dicom\r\n\r\n");
        body.extend_from_slice(&file_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        Self {
            content_type: format!(
                "multipart/related; type=\"application/dicom\"; boundary=\"{boundary}\""
            ),
            body: body.into(),
        }
    }

    /// DICOM JSON metadata plus bulk-data parts (plan-49).
    fn json(obj: &DefaultDicomObject) -> Result<Self, BackendError> {
        let encoded = json_instance::encode_stow_json(obj)
            .map_err(|e| BackendError(format!("STOW-RS (DICOM JSON): {e}")))?;
        Ok(Self {
            content_type: encoded.content_type,
            body: encoded.body.into(),
        })
    }
}

/// Outcome of one STOW-RS POST attempt.
enum StowError {
    /// No response, but the attempt ended quickly — connection refused, reset,
    /// or closed in flight. Cheap to repeat, so it follows the full ladder.
    Retryable(String),
    /// The entire budget elapsed with no response. Observed cause is a receiver
    /// that has fallen behind the push: the same instance a bulk transfer
    /// cannot land is accepted immediately when sent on its own afterwards.
    /// So the retry is worth making, but only after [`STOW_DRAIN_BACKOFF`] —
    /// long enough for the receiver's backlog to clear — and on a connection
    /// this exchange has not already been stuck on.
    TimedOut(String),
    Fatal(String),
}

/// Pause before re-POSTing after a full-budget timeout, sized to let a
/// receiver's ingest backlog drain. The sub-second entries in
/// [`STOW_RETRY_DELAYS_MS`] are useless here — a queue that takes a minute to
/// clear is in exactly the same state 500 ms later.
const STOW_DRAIN_BACKOFF: Duration = Duration::from_secs(60);

/// Budget for one STOW-RS POST, overriding the client-wide default.
///
/// Deliberately flat rather than scaled by payload. Measured throughput to a
/// healthy receiver runs 8–88 MB/s, so even a 113 MB instance needs well under
/// a minute of wire time; what the budget actually has to survive is
/// receiver-side queueing, which is size-independent — a 20 KB instance has
/// been observed waiting 63 s alongside 100 MB ones and completing normally.
/// Scaling by size only inflates the worst case for objects a receiver never
/// answers on.
const STOW_TIMEOUT: Duration = Duration::from_secs(120);

/// How many attempts may end in a full-budget timeout before giving up.
const MAX_TIMEOUT_ATTEMPTS: usize = 2;

impl DicomwebBackend {
    /// Store one instance via STOW-RS.
    ///
    /// Each attempt is admitted through [`StoreGate`], so an instance large
    /// enough to hold the bottleneck queue full runs with nothing else on the
    /// wire. Transport-level failures are re-POSTed along
    /// [`STOW_RETRY_DELAYS_MS`]; re-POSTing is safe, since a receiver that did
    /// ingest the instance before going quiet sees the retry as an ordinary
    /// duplicate store of the same SOP Instance UID, not a new one.
    fn stow_rs(&self, payload: StowPayload) -> Result<(), BackendError> {
        let url = self.endpoint("studies");
        let mut last_err = String::new();
        let mut timeouts = 0usize;
        // Set after a timeout so the next attempt runs on its own client, and
        // therefore its own connection pool: whatever the previous exchange was
        // stuck on — a backed-up receiver or a connection it had given up
        // reading — the retry does not inherit it.
        let mut fresh_client: Option<Client> = None;
        for (attempt, &wait_ms) in std::iter::once(&0u64)
            .chain(STOW_RETRY_DELAYS_MS.iter())
            .enumerate()
        {
            if attempt > 0 {
                let wait = if fresh_client.is_some() {
                    STOW_DRAIN_BACKOFF
                } else {
                    Duration::from_millis(wait_ms)
                };
                warn!(
                    "STOW-RS retry {attempt} for {url} in {} s{} after: {last_err}",
                    wait.as_secs_f32(),
                    if fresh_client.is_some() {
                        " on a fresh connection"
                    } else {
                        ""
                    }
                );
                std::thread::sleep(wait);
            }
            let client = fresh_client.as_ref().unwrap_or(&self.client);
            // Held for this attempt only: a large upload takes the wire
            // exclusively, but must not keep holding it across a drain backoff.
            let _pass = self.store_gate.admit(payload.body.len());
            match self.stow_rs_attempt(client, &url, &payload) {
                Ok(()) => return Ok(()),
                Err(StowError::Retryable(detail)) => last_err = detail,
                Err(StowError::TimedOut(detail)) => {
                    last_err = detail;
                    timeouts += 1;
                    if timeouts >= MAX_TIMEOUT_ATTEMPTS {
                        break;
                    }
                    fresh_client = Some(build_http_client(STOW_TIMEOUT, &self.auth));
                }
                Err(StowError::Fatal(detail)) => {
                    error!("STOW-RS failed for {url}: {detail}");
                    return Err(BackendError(format!("STOW-RS failed for {url}: {detail}")));
                }
            }
        }
        error!(
            "STOW-RS request failed for {url} after {} attempts: {last_err}",
            STOW_RETRY_DELAYS_MS.len() + 1
        );
        Err(BackendError(format!(
            "STOW-RS request failed for {url}: {last_err}"
        )))
    }

    /// One STOW-RS POST. `RequestBuilder::body` consumes its body, so each
    /// attempt sends a cheap clone of the prepared payload.
    fn stow_rs_attempt(
        &self,
        client: &Client,
        url: &str,
        payload: &StowPayload,
    ) -> Result<(), StowError> {
        let body = payload.body.clone();
        debug!(
            "STOW-RS POST {} ({} bytes payload, {} s timeout)",
            url,
            body.len(),
            STOW_TIMEOUT.as_secs()
        );
        // Wall time across `send()` is the only local measure of what the
        // upload actually achieved: reqwest arms the request deadline and
        // begins writing the body in the same future, so elapsed-vs-timeout
        // separates "we never got the bytes out" from "the receiver answered
        // slowly", without needing a packet capture on either end.
        let payload_len = body.len();
        let started = Instant::now();
        let resp = client
            .post(url)
            .header("Content-Type", payload.content_type.as_str())
            .timeout(STOW_TIMEOUT)
            .body(body)
            .send()
            .map_err(|e| {
                // Log the whole source chain — reqwest's own Display stops at
                // "error sending request for url (…)" and drops the reason
                // (operation timed out, connection refused, …).
                let detail = format!(
                    "{}{} (after {:.1} s of a {} s budget, {} bytes payload)",
                    reqwest_error_chain(&e),
                    https_mismatch_hint(url, &e),
                    started.elapsed().as_secs_f64(),
                    STOW_TIMEOUT.as_secs(),
                    payload_len
                );
                if e.is_timeout() {
                    StowError::TimedOut(detail)
                } else if is_transient_request_error(&e) {
                    StowError::Retryable(detail)
                } else {
                    StowError::Fatal(detail)
                }
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = resp.text().unwrap_or_default();
            let hint = if status == reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE {
                self.encoding_hint()
            } else {
                String::new()
            };
            return Err(StowError::Fatal(format!("HTTP {status} {body_text}{hint}")));
        }
        let elapsed = started.elapsed();
        info!(
            "STOW-RS complete: HTTP {} for {url} ({} bytes in {:.2} s, {:.1} MB/s)",
            resp.status().as_u16(),
            payload_len,
            elapsed.as_secs_f64(),
            payload_len as f64 / elapsed.as_secs_f64().max(0.001) / 1_048_576.0
        );
        Ok(())
    }

    /// Retrieve one instance in the connection's [`InstanceEncoding`], bounded
    /// at `stop_tag` when given. Every caller gets a `DefaultDicomObject`
    /// either way.
    fn fetch_instance_object(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        stop_tag: Option<dicom_core::Tag>,
    ) -> Result<DefaultDicomObject, BackendError> {
        match self.encoding {
            InstanceEncoding::Part10 => {
                // The whole instance comes over the wire; bounding the *parse*
                // at `stop_tag` still avoids decoding and allocating the heavy
                // trailing payload (e.g. RT Dose pixel data).
                let bytes = self.fetch_instance_bytes(
                    study_instance_uid,
                    series_instance_uid,
                    sop_instance_uid,
                )?;
                let mut opts = OpenFileOptions::new().read_preamble(ReadPreamble::Auto);
                if let Some(tag) = stop_tag {
                    opts = opts.read_until(tag);
                }
                opts.from_reader(std::io::Cursor::new(bytes))
                    .map_err(|e| BackendError(format!("Failed to parse DICOM: {e}")))
            }
            InstanceEncoding::Json => self.fetch_instance_json(
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
                stop_tag,
            ),
        }
    }

    /// Retrieve one instance as DICOM JSON metadata plus bulk data (plan-49).
    ///
    /// Bulk data past `stop_tag` is never requested, so a header-only load
    /// (RT Dose, plan scans) costs one metadata request and no pixel transfer.
    fn fetch_instance_json(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        stop_tag: Option<dicom_core::Tag>,
    ) -> Result<DefaultDicomObject, BackendError> {
        let url = self.endpoint(&format!(
            "studies/{study_instance_uid}/series/{series_instance_uid}/instances/{sop_instance_uid}/metadata"
        ));
        debug!("WADO-RS GET {url}");
        let started = Instant::now();
        let resp = self
            .client
            .get(url.clone())
            .header("Accept", "application/dicom+json")
            .send()
            .map_err(|e| {
                error!("WADO-RS request failed for {url}: {e}");
                BackendError(format!("WADO-RS request failed for {url}: {e}"))
            })?;
        let resp = self.wado_check_status(&url, resp)?;
        let datasets = resp
            .json::<Vec<Value>>()
            .map_err(|e| BackendError(format!("Invalid DICOM JSON metadata from {url}: {e}")))?;
        let Some(dataset) = datasets.into_iter().next() else {
            return Err(BackendError(format!(
                "WADO-RS metadata from {url} is empty"
            )));
        };
        let prepared = json_instance::prepare_metadata(dataset)
            .map_err(|e| BackendError(format!("WADO-RS metadata from {url}: {e}")))?;
        debug!(
            "WADO-RS metadata for sop={sop_instance_uid} in {:.0} ms, {} bulk reference(s)",
            started.elapsed().as_secs_f64() * 1000.0,
            prepared.bulk.len()
        );

        let base = reqwest::Url::parse(&url)
            .map_err(|e| BackendError(format!("Invalid DICOMweb URL {url}: {e}")))?;
        let obj = json_instance::assemble(prepared, stop_tag, |bref| {
            self.fetch_bulk(&base, bref).map_err(|e| e.0)
        })
        .map_err(|e| BackendError(format!("WADO-RS sop={sop_instance_uid}: {e}")))?;
        debug!(
            "WADO-RS JSON instance sop={sop_instance_uid} assembled in {:.0} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(obj)
    }

    /// Fetch one bulk data value named by a metadata `BulkDataURI`. A relative
    /// URI resolves against the metadata request URL.
    fn fetch_bulk(&self, base: &reqwest::Url, bref: &BulkRef) -> Result<BulkValue, BackendError> {
        let url = base
            .join(&bref.uri)
            .map_err(|e| BackendError(format!("Invalid BulkDataURI {}: {e}", bref.uri)))?;
        // Pixel data in whatever syntax the server holds it, so compressed
        // frames arrive compressed; any other value as plain bytes.
        let accept = if bref.is_pixel_data() {
            "multipart/related; type=\"application/octet-stream\"; transfer-syntax=*"
        } else {
            "multipart/related; type=\"application/octet-stream\""
        };
        debug!("WADO-RS GET {url} (bulk data)");
        let resp = self
            .client
            .get(url.clone())
            .header("Accept", accept)
            .send()
            .map_err(|e| BackendError(format!("WADO-RS bulk request failed for {url}: {e}")))?;
        let resp = self.wado_check_status(url.as_str(), resp)?;
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = resp
            .bytes()
            .map_err(|e| BackendError(format!("Could not read bulk data from {url}: {e}")))?;

        let is_multipart = content_type
            .as_deref()
            .is_some_and(|ct| json::bare_media_type(ct) == "multipart/related");
        let parts = if is_multipart {
            multipart_parts(&body, content_type.as_deref())
                .ok_or_else(|| BackendError(format!("Malformed multipart bulk data from {url}")))?
                .into_iter()
                .map(|p| BulkPart {
                    content_type: p.header(&body, "content-type").map(str::to_owned),
                    body: body.slice(p.body),
                })
                .collect()
        } else {
            vec![BulkPart { content_type, body }]
        };
        json_instance::bulk_value_from_parts(parts, bref.is_pixel_data())
            .map_err(|e| BackendError(format!("Bulk data from {url}: {e}")))
    }

    /// Pass a successful WADO-RS response through; turn anything else into an
    /// error, naming the configured encoding when the server refused it.
    fn wado_check_status(
        &self,
        url: &str,
        resp: reqwest::blocking::Response,
    ) -> Result<reqwest::blocking::Response, BackendError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().unwrap_or_default();
        error!("WADO-RS HTTP {status} for {url}: {body}");
        let hint = if status == reqwest::StatusCode::NOT_ACCEPTABLE {
            self.encoding_hint()
        } else {
            String::new()
        };
        Err(BackendError(format!(
            "WADO-RS request failed for {url}: HTTP {status} {body}{hint}"
        )))
    }

    /// Appended to a 406/415: which encoding was asked for, and where it is
    /// set. The setting is never changed on the user's behalf.
    /// [`is_encoding_refusal`] recognises an error by it.
    fn encoding_hint(&self) -> String {
        format!(
            "{ENCODING_REFUSED} {} (this connection's \"Instance encoding\" setting is \
             \"{}\"; change it in the connection settings if the server does not support it)",
            self.encoding.media_type(),
            self.encoding.label()
        )
    }

    /// Fetch raw Part-10 bytes for a single instance, stripping multipart wrapper if present.
    ///
    /// The bytes stay in the response's own buffer — a multipart part is a
    /// slice of it — rather than being copied out: a plan dose is ~100 MB.
    fn fetch_instance_bytes(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
    ) -> Result<impl AsRef<[u8]> + use<>, BackendError> {
        let suffix = format!(
            "studies/{study_instance_uid}/series/{series_instance_uid}/instances/{sop_instance_uid}"
        );
        let url = self.endpoint(&suffix);
        debug!("WADO-RS GET {url}");

        let started = Instant::now();
        let resp = self
            .client
            .get(url.clone())
            .header("Accept", "application/dicom")
            .send()
            .map_err(|e| {
                error!("WADO-RS request failed for {url}: {e}");
                BackendError(format!("WADO-RS request failed for {url}: {e}"))
            })?;

        let resp = self.wado_check_status(&url, resp)?;
        let body = resp
            .bytes()
            .map_err(|e| BackendError(format!("Could not read WADO-RS response body: {e}")))?;

        // Request sent → whole body in hand: server time plus transfer.
        debug!(
            "WADO-RS received {} bytes for sop={sop_instance_uid} in {:.0} ms",
            body.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        if body.starts_with(b"--")
            && let Some(range) = first_multipart_body(&body)
        {
            return Ok(body.slice(range));
        }
        Ok(body)
    }
}

// ---------------------------------------------------------------------------
// SEND-RS URL builder
// ---------------------------------------------------------------------------

fn send_rs_url(base: &str, scope: &SendRsScope<'_>, tx_uid: &str) -> String {
    match scope {
        SendRsScope::Studies => format!("{base}/studies/send-requests/{tx_uid}"),
        SendRsScope::Series { study_uid } => {
            format!("{base}/studies/{study_uid}/series/send-requests/{tx_uid}")
        }
        SendRsScope::Instances {
            study_uid,
            series_uid,
        } => format!(
            "{base}/studies/{study_uid}/series/{series_uid}/instances/send-requests/{tx_uid}"
        ),
    }
}

impl SendRsCapable for DicomwebBackend {
    fn post_send_request(
        &self,
        scope: SendRsScope<'_>,
        tx_uid: &str,
        destination_url: &str,
        extra_params: &[(String, String)],
    ) -> Result<SendRsResult, BackendError> {
        let url_str = send_rs_url(&self.base_url, &scope, tx_uid);
        let mut req_url = reqwest::Url::parse(&url_str)
            .map_err(|e| BackendError(format!("Invalid SEND-RS URL {url_str}: {e}")))?;
        {
            let mut q = req_url.query_pairs_mut();
            q.append_pair("destination", destination_url);
            for (k, v) in extra_params {
                q.append_pair(k, v);
            }
        }
        debug!("SEND-RS POST {req_url}");

        let resp = self
            .client
            .post(req_url.clone())
            .header("Accept", "application/dicom+json")
            .header("Content-Length", "0")
            .send()
            .map_err(|e| BackendError(format!("SEND-RS POST failed for {url_str}: {e}")))?;

        let http_status = resp.status().as_u16();
        match http_status {
            202 => {
                let retry_after = resp
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let body = resp
                    .json::<serde_json::Value>()
                    .unwrap_or(serde_json::Value::Null);
                let mut result = parse_send_result(&body, http_status);
                result.retry_after = retry_after;
                info!("SEND-RS POST accepted: tx={tx_uid}");
                Ok(result)
            }
            409 => Err(BackendError(
                "SEND-RS: duplicate transaction UID — retry with a new UID".to_owned(),
            )),
            _ => {
                let body = resp.text().unwrap_or_default();
                error!("SEND-RS POST HTTP {http_status} for {url_str}: {body}");
                Err(BackendError(format!(
                    "SEND-RS POST failed: HTTP {http_status} {body}"
                )))
            }
        }
    }

    fn get_send_result(
        &self,
        scope: SendRsScope<'_>,
        tx_uid: &str,
    ) -> Result<SendRsResult, BackendError> {
        let url_str = send_rs_url(&self.base_url, &scope, tx_uid);
        debug!("SEND-RS GET {url_str}");

        let resp = self
            .client
            .get(&url_str)
            .header("Accept", "application/dicom+json")
            .send()
            .map_err(|e| BackendError(format!("SEND-RS GET failed for {url_str}: {e}")))?;

        let http_status = resp.status().as_u16();
        match http_status {
            200 | 202 => {
                let retry_after = resp
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let body = resp
                    .json::<serde_json::Value>()
                    .unwrap_or(serde_json::Value::Null);
                let mut result = parse_send_result(&body, http_status);
                result.retry_after = retry_after;
                Ok(result)
            }
            404 => Err(BackendError(format!(
                "SEND-RS: transaction not found: {tx_uid}"
            ))),
            410 => Err(BackendError(format!(
                "SEND-RS: transaction expired (410 Gone): {tx_uid}"
            ))),
            _ => {
                let body = resp.text().unwrap_or_default();
                error!("SEND-RS GET HTTP {http_status} for {url_str}: {body}");
                Err(BackendError(format!(
                    "SEND-RS GET failed: HTTP {http_status} {body}"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CapabilitiesBody, ChangesResponse, DicomwebBackend, FeedLevel, MAX_TIMEOUT_ATTEMPTS,
        STOW_DRAIN_BACKOFF, STOW_RETRY_DELAYS_MS, STOW_TIMEOUT, feed_level, feed_state,
        is_encoding_refusal, non_empty,
    };
    use crate::backend::BackendError;
    use crate::backend::delta::{DeltaOutcome, DeltaProbe, ProbeState};
    use crate::config::DicomWebConfig;
    use std::sync::atomic::Ordering;

    /// A receiver that never answers must not hold a store worker open-endedly:
    /// the worst case is the capped number of full-budget attempts plus the
    /// drain backoff between them.
    #[test]
    fn unresponsive_receiver_is_bounded() {
        // N full-budget attempts are separated by N-1 drain backoffs.
        let worst_case = STOW_TIMEOUT.as_secs() * MAX_TIMEOUT_ATTEMPTS as u64
            + STOW_DRAIN_BACKOFF.as_secs() * (MAX_TIMEOUT_ATTEMPTS as u64 - 1);
        assert_eq!(worst_case, 300);
    }

    /// The drain backoff has to outlast the receiver stalls actually measured
    /// (~63 s of queueing), or the retry just meets the same backlog.
    #[test]
    fn drain_backoff_outlasts_the_short_ladder() {
        let short_ladder: u64 = STOW_RETRY_DELAYS_MS.iter().sum();
        assert!(STOW_DRAIN_BACKOFF.as_millis() as u64 > short_ladder * 10);
    }

    // ── Change feed discovery (plan-41 §4) ────────────────────────────────

    /// Does this capabilities document describe a feed this client can use?
    ///
    /// Mirrors the predicate in `discover_change_feed` so the decision can be
    /// tested against fixtures without HTTP.
    fn chosen_level(json: &str) -> Option<FeedLevel> {
        serde_json::from_str::<CapabilitiesBody>(json)
            .ok()
            .and_then(|b| b.changes)
            .and_then(|c| c.changes_rs)
            .and_then(|s| feed_level(&s))
    }

    fn feed_usable(json: &str) -> bool {
        chosen_level(json).is_some()
    }

    const WITH_LEVEL: &str = r#"{
        "studies": {"QIDO-RS": {"description": "q", "mimeTypes": []}},
        "changes": {"CHANGES-RS": {
            "description": "Change log",
            "mimeTypes": ["application/json"],
            "queryParameters": ["since", "limit", "patient", "level"]
        }}
    }"#;

    #[test]
    fn a_feed_advertising_level_but_no_values_falls_back_to_patient() {
        // A gateway from before `levels` existed. `patient` has been accepted
        // for as long as `level` has, so this is safe to assume — and assuming
        // `series` instead would earn a 400 on every poll.
        assert_eq!(chosen_level(WITH_LEVEL), Some(FeedLevel::Patient));
    }

    #[test]
    fn the_finest_advertised_level_is_chosen() {
        let with_series = r#"{"changes": {"CHANGES-RS": {
            "description": "Change log",
            "mimeTypes": ["application/json"],
            "queryParameters": ["since", "limit", "patient", "level"],
            "levels": ["instance", "patient", "series"]
        }}}"#;
        assert_eq!(chosen_level(with_series), Some(FeedLevel::Series));
    }

    #[test]
    fn a_server_advertising_only_instance_level_has_no_usable_feed() {
        // Polling the raw log would mean paging through one row per stored
        // instance to learn where to put a marker — the cost the collapse
        // levels exist to avoid.
        let instance_only = r#"{"changes": {"CHANGES-RS": {
            "description": "Change log",
            "mimeTypes": ["application/json"],
            "queryParameters": ["since", "limit", "level"],
            "levels": ["instance"]
        }}}"#;
        assert_eq!(chosen_level(instance_only), None);
    }

    #[test]
    fn no_changes_key_means_no_feed() {
        // Exactly today's gateway document, before plan 16 landed. This is the
        // backward-compatibility case: it must parse, and it must not enable
        // polling.
        let legacy = r#"{"studies": {
            "QIDO-RS":  {"description": "q", "mimeTypes": ["application/dicom+json"]},
            "WADO-RS":  {"description": "r", "mimeTypes": []},
            "STOW-RS":  {"description": "s", "mimeTypes": []},
            "SEND-RS":  {"description": "p", "mimeTypes": []}
        }}"#;
        assert!(
            serde_json::from_str::<CapabilitiesBody>(legacy).is_ok(),
            "a pre-plan-16 capabilities document must still deserialize"
        );
        assert!(!feed_usable(legacy));
    }

    #[test]
    fn a_feed_without_level_is_not_usable() {
        // Feature-tested, not version-tested: without server-side collapsing
        // the client would have to paginate the raw instance log, which is the
        // cost the feed exists to avoid.
        let no_level = r#"{"changes": {"CHANGES-RS": {
            "description": "Change log",
            "mimeTypes": ["application/json"],
            "queryParameters": ["since", "limit"]
        }}}"#;
        assert!(!feed_usable(no_level));
    }

    // ── The delta probe (plan-46 §4.4.1) ──────────────────────────────────

    /// A backend pointed at an address nothing is listening on, so any HTTP
    /// request the probe made would be obvious: it would have to time out.
    fn unreachable_backend() -> DicomwebBackend {
        // TEST-NET-1 (RFC 5737), never routable.
        DicomwebBackend::new(DicomWebConfig::new("http://192.0.2.1:1/dicom-web"))
    }

    fn reason(outcome: &DeltaOutcome) -> &'static str {
        match outcome {
            DeltaOutcome::Unknown(r) => r,
            DeltaOutcome::UpToDate { .. } => "up-to-date",
            DeltaOutcome::Scoped { .. } => "scoped",
        }
    }

    /// The path essentially every DICOMweb connection takes: Orthanc, the cloud
    /// services, every archive we do not recognise. The capabilities document
    /// has no `changes` key, so the probe answers `Unknown` **without issuing a
    /// request** and the connect is a full sweep under a painted tree.
    #[test]
    fn a_server_with_no_advertised_feed_yields_unknown_and_issues_no_request() {
        let backend = unreachable_backend();
        // What `discover_change_feed` settles on for such a document.
        backend
            .feed_state
            .store(feed_state::DISABLED, Ordering::Relaxed);

        let started = std::time::Instant::now();
        let outcome = backend.probe(&ProbeState {
            feed_cursor: Some(10),
            ..ProbeState::default()
        });

        assert_eq!(reason(&outcome), "no delta capability");
        // A request to an unroutable address cannot return this fast.
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "the probe must not have gone to the network"
        );
    }

    /// An advertised feed with nothing to replay from is not "nothing changed":
    /// `poll_changes(None)` deliberately reports nothing while it establishes a
    /// cursor, and reading that as up-to-date is exactly the silent wrong answer
    /// of plan-46 §9.2.
    #[test]
    fn an_advertised_feed_with_no_stored_cursor_yields_unknown_without_polling() {
        let backend = unreachable_backend();
        backend
            .feed_state
            .store(feed_state::ENABLED, Ordering::Relaxed);

        let started = std::time::Instant::now();
        let outcome = backend.probe(&ProbeState::default());

        assert_eq!(reason(&outcome), "no stored feed cursor");
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
    }

    #[test]
    fn a_changed_series_entry_parses_and_empty_coordinates_become_none() {
        // The feed reports a coordinate its entry did not name as the empty
        // string — a study-scoped deletion has no series UID.
        let r: ChangesResponse = serde_json::from_str(
            r#"{"series": [
                 {"patient_id": "P1", "study_instance_uid": "1.2", "series_instance_uid": "1.2.3"},
                 {"patient_id": "P1", "study_instance_uid": "1.9", "series_instance_uid": ""}
               ], "last": 12}"#,
        )
        .unwrap();
        assert_eq!(r.series.len(), 2);
        assert_eq!(
            non_empty(r.series[0].series_instance_uid.clone()),
            Some("1.2.3".to_owned())
        );
        assert_eq!(non_empty(r.series[1].series_instance_uid.clone()), None);
        assert!(
            r.patients.is_empty(),
            "a series-level answer fills only `series`"
        );
    }

    #[test]
    fn unknown_services_and_resources_are_ignored() {
        // A future gateway advertising more must not break this client.
        let extended = r#"{
            "studies": {"QIDO-RS": {"description": "q", "mimeTypes": []},
                        "FUTURE-RS": {"description": "?", "mimeTypes": []}},
            "changes": {"CHANGES-RS": {
                "description": "Change log",
                "mimeTypes": ["application/json"],
                "queryParameters": ["since", "limit", "patient", "level", "wait"],
                "levels": ["instance", "patient", "series", "study"]
            }},
            "workitems": {"UPS-RS": {"description": "?", "mimeTypes": []}}
        }"#;
        assert!(feed_usable(extended));
    }

    /// Opt-in end-to-end check of the JSON instance encoding against a live
    /// server: `DICOMWEB_JSON_TEST_URL=https://host/dicom-web cargo test`.
    /// Retrieves the first instance the server lists both ways and compares.
    /// A no-op when the variable is unset — never a hardcoded server.
    #[test]
    fn json_encoding_matches_part10_against_a_live_server() {
        use crate::backend::{DicomBackend, StudyQuery};
        use crate::config::InstanceEncoding;

        let Ok(url) = std::env::var("DICOMWEB_JSON_TEST_URL") else {
            return;
        };
        let backend_with = |encoding| {
            let mut cfg = DicomWebConfig::new(url.clone());
            cfg.instance_encoding = encoding;
            DicomwebBackend::new(cfg)
        };
        let binary = backend_with(InstanceEncoding::Part10);
        let json = backend_with(InstanceEncoding::Json);

        let patients = binary.query_studies(&StudyQuery::default()).unwrap();
        let study = &patients.first().expect("server lists no studies").studies[0];
        let series = binary.query_series(&study.study_instance_uid).unwrap();
        let series = series.first().expect("study has no series");
        let instances = binary
            .query_instances(
                &study.study_instance_uid,
                &series.series_instance_uid,
                &series.modality,
            )
            .unwrap();
        let inst = instances.first().expect("series has no instances");
        let fetch = |b: &DicomwebBackend| {
            b.get_instance_object(
                &study.study_instance_uid,
                &series.series_instance_uid,
                &inst.sop_instance_uid,
                &inst.sop_class_uid,
            )
            .unwrap()
        };
        let a = fetch(&binary);
        let b = fetch(&json);
        let tags = |o: &dicom_object::DefaultDicomObject| {
            o.iter().map(|e| e.header().tag).collect::<Vec<_>>()
        };
        assert_eq!(tags(&a), tags(&b));
        assert_eq!(
            a.meta().media_storage_sop_instance_uid(),
            b.meta().media_storage_sop_instance_uid()
        );

        let header = json
            .get_instance_object_until(
                &study.study_instance_uid,
                &series.series_instance_uid,
                &inst.sop_instance_uid,
                &inst.sop_class_uid,
                dicom_core::Tag(0x7FE0, 0x0010),
            )
            .unwrap();
        assert!(header.get(dicom_core::Tag(0x7FE0, 0x0010)).is_none());
    }

    #[test]
    fn a_changes_response_parses_with_fields_missing() {
        // `done` defaults to true: a server that omits it must not be polled in
        // a tight loop as though it were permanently backlogged.
        let r: ChangesResponse = serde_json::from_str(r#"{"last": 7}"#).unwrap();
        assert_eq!(r.last, 7);
        assert!(r.patients.is_empty());
        assert!(r.done);
        assert!(!r.truncated);

        let full: ChangesResponse = serde_json::from_str(
            r#"{"patients": ["P1", "P2"], "last": 9, "done": false, "truncated": true}"#,
        )
        .unwrap();
        assert_eq!(full.patients, vec!["P1", "P2"]);
        assert!(!full.done);
        assert!(full.truncated);
    }

    /// The batch's fail-fast recognises a refusal by the hint text, so the two
    /// must not drift apart.
    #[test]
    fn encoding_hint_is_recognised_as_a_refusal() {
        let backend = unreachable_backend();
        let refused = BackendError(format!(
            "HTTP 406 Not Acceptable{}",
            backend.encoding_hint()
        ));
        assert!(is_encoding_refusal(&refused));
        assert!(!is_encoding_refusal(&BackendError(
            "WADO-RS request failed: HTTP 404 Not Found".to_owned()
        )));
    }
}
