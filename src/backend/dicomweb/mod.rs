//! DICOMweb backend using QIDO-RS for queries and WADO-RS for retrieval.

mod delete;
pub(crate) mod http;
mod json;
mod store_gate;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dicom_object::{DefaultDicomObject, OpenFileOptions, file::ReadPreamble};
use log::{debug, error, info, warn};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::Value;

use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, QueryCancel,
    SendRsCapable, SendRsResult, SendRsScope, Series, Study, StudyQuery, is_image_modality,
    is_rtdose, is_rtplan, is_rtstruct, parse_send_result,
};
use crate::config::DicomWebConfig;
use http::{
    build_http_client, https_mismatch_hint, is_transient_request_error, reqwest_error_chain,
};
use json::{collect_attributes, extract_first_multipart_body, get_tag_str};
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
}

#[derive(Debug, Clone, Deserialize)]
pub struct CapabilitiesBody {
    pub studies: Option<ResourceCapabilities>,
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
    /// see [`DicomwebBackend::stow_rs_bytes`].
    jwt_token: Option<String>,
    /// Keeps large uploads off the wire while anything else is on it.
    store_gate: StoreGate,
}

impl DicomwebBackend {
    pub fn new(config: DicomWebConfig) -> Self {
        let client = build_http_client(Duration::from_secs(30), config.jwt_token.as_deref());

        Self {
            base_url: config.address.trim_end_matches('/').to_owned(),
            client,
            jwt_token: config.jwt_token,
            store_gate: StoreGate::new(),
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

                for ds in self.send_json_query("studies", &params)? {
                    let study_uid = get_tag_str(&ds, "0020000D");
                    if study_uid.is_empty() || seen_study_uids.insert(study_uid) {
                        datasets.push(ds);
                    }
                }
            }
        }

        let mut grouped: BTreeMap<String, Patient> = BTreeMap::new();

        for ds in datasets {
            let patient_id = get_tag_str(&ds, "00100020");
            let patient_name = get_tag_str(&ds, "00100010");
            let birth_date = get_tag_str(&ds, "00100030");
            let sex = get_tag_str(&ds, "00100040");

            let study = Study {
                study_instance_uid: get_tag_str(&ds, "0020000D"),
                study_date: get_tag_str(&ds, "00080020"),
                study_description: get_tag_str(&ds, "00081030"),
                accession_number: get_tag_str(&ds, "00080050"),
                series: Vec::new(),
                attributes: collect_attributes(&ds),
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

        let patients: Vec<Patient> = grouped.into_values().collect();
        info!("QIDO-RS query_studies: {} patient(s) found", patients.len());
        Ok(patients)
    }
}

/// Test reachability of a DICOMWeb endpoint.
///
/// Tries `OPTIONS` first (PS3.18 §8.9), then `GET {base}/health`, then `HEAD`
/// on the base URL as a last resort.
/// Returns `Ok(description)` or `Err(message)`.
pub fn echo(config: &DicomWebConfig) -> Result<String, String> {
    let base = config.address.trim_end_matches('/');
    let client = build_http_client(Duration::from_secs(10), config.jwt_token.as_deref());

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
    let client = build_http_client(Duration::from_secs(10), config.jwt_token.as_deref());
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

impl DicomBackend for DicomwebBackend {
    fn name(&self) -> &str {
        &self.base_url
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_impl(query, &QueryCancel::none())
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        _on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_impl(query, cancel)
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
        let bytes =
            self.fetch_instance_bytes(study_instance_uid, series_instance_uid, sop_instance_uid)?;
        OpenFileOptions::new()
            .read_preamble(ReadPreamble::Auto)
            .from_reader(std::io::Cursor::new(bytes))
            .map_err(|e| BackendError(format!("Failed to parse DICOM: {e}")))
    }

    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        _sop_class_uid: &str,
        stop_tag: dicom_core::Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        // WADO-RS retrieves the whole instance, so the network transfer is not reduced;
        // parsing only up to `stop_tag` still avoids decoding and allocating the heavy
        // trailing payload (e.g. RT Dose pixel data) into the in-memory object.
        debug!("WADO-RS get_instance_until: sop={sop_instance_uid} stop={stop_tag}");
        let bytes =
            self.fetch_instance_bytes(study_instance_uid, series_instance_uid, sop_instance_uid)?;
        OpenFileOptions::new()
            .read_preamble(ReadPreamble::Auto)
            .read_until(stop_tag)
            .from_reader(std::io::Cursor::new(bytes))
            .map_err(|e| BackendError(format!("Failed to parse DICOM: {e}")))
    }

    fn get_series_objects(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        debug!("WADO-RS get_series_objects: series={series_instance_uid}");
        let instances = self.query_instances(study_instance_uid, series_instance_uid, "")?;

        // Fetch all instances in parallel, one thread per instance.
        let base_url = Arc::new(self.base_url.clone());
        let study_uid = Arc::new(study_instance_uid.to_owned());
        let series_uid = Arc::new(series_instance_uid.to_owned());

        let handles: Vec<_> = instances
            .into_iter()
            .map(|inst| {
                let base_url = Arc::clone(&base_url);
                let study_uid = Arc::clone(&study_uid);
                let series_uid = Arc::clone(&series_uid);
                let sop_uid = inst.sop_instance_uid.clone();
                let client = self.client.clone();
                std::thread::spawn(move || -> Result<DefaultDicomObject, BackendError> {
                    // Ephemeral backend used only to reach `fetch_instance_bytes`.
                    // The token already rides on `client`'s default headers, and
                    // this instance never stores, so it needs no retry client.
                    let backend = DicomwebBackend {
                        base_url: (*base_url).clone(),
                        client,
                        jwt_token: None,
                        store_gate: StoreGate::new(),
                    };
                    backend
                        .fetch_instance_bytes(&study_uid, &series_uid, &sop_uid)
                        .and_then(|bytes| {
                            OpenFileOptions::new()
                                .read_preamble(ReadPreamble::Auto)
                                .from_reader(std::io::Cursor::new(bytes))
                                .map_err(|e| BackendError(format!("Failed to parse DICOM: {e}")))
                        })
                })
            })
            .collect();

        let total = handles.len();
        let mut received = 0usize;
        for handle in handles {
            match handle.join() {
                Ok(Ok(obj)) => {
                    received += 1;
                    on_instance(obj);
                }
                Ok(Err(e)) => {
                    error!("WADO-RS instance fetch failed for series={series_instance_uid}: {e}");
                    return Err(e);
                }
                Err(_) => return Err(BackendError("WADO-RS fetch thread panicked".to_owned())),
            }
        }
        info!(
            "WADO-RS get_series_objects: {received}/{total} instances fetched for series={series_instance_uid}"
        );
        Ok(())
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        info!("STOW-RS store_instance: {}", file_path.display());
        let file_bytes = std::fs::read(file_path)
            .map_err(|e| BackendError(format!("STOW-RS: read file: {e}")))?;
        self.stow_rs_bytes(file_bytes)
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        let sop = obj
            .meta()
            .media_storage_sop_instance_uid()
            .trim()
            .to_owned();
        info!("STOW-RS store_instance_object: sop={sop}");
        let mut file_bytes: Vec<u8> = Vec::new();
        obj.write_all(&mut file_bytes)
            .map_err(|e| BackendError(format!("STOW-RS: serialize object: {e}")))?;
        self.stow_rs_bytes(file_bytes)
    }

    fn as_send_rs_capable(&self) -> Option<&dyn SendRsCapable> {
        Some(self)
    }
}

/// Backoff before re-POSTing a STOW-RS request that failed at the transport
/// level. Deliberately short: the usual cause is a receiver that stalled under
/// the parallel store load and recovers within a second or two.
const STOW_RETRY_DELAYS_MS: &[u64] = &[500, 2_000];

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
    /// Store one Part-10 instance via STOW-RS.
    ///
    /// Each attempt is admitted through [`StoreGate`], so an instance large
    /// enough to hold the bottleneck queue full runs with nothing else on the
    /// wire. Transport-level failures are re-POSTed along
    /// [`STOW_RETRY_DELAYS_MS`]; re-POSTing is safe, since a receiver that did
    /// ingest the instance before going quiet sees the retry as an ordinary
    /// duplicate store of the same SOP Instance UID, not a new one.
    fn stow_rs_bytes(&self, file_bytes: Vec<u8>) -> Result<(), BackendError> {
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
            let _pass = self.store_gate.admit(file_bytes.len());
            match self.stow_rs_attempt(client, &url, &file_bytes) {
                Ok(()) => return Ok(()),
                Err(StowError::Retryable(detail)) => last_err = detail,
                Err(StowError::TimedOut(detail)) => {
                    last_err = detail;
                    timeouts += 1;
                    if timeouts >= MAX_TIMEOUT_ATTEMPTS {
                        break;
                    }
                    fresh_client =
                        Some(build_http_client(STOW_TIMEOUT, self.jwt_token.as_deref()));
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

    /// One STOW-RS POST. The multipart body is rebuilt per attempt because
    /// `RequestBuilder::body` consumes it.
    fn stow_rs_attempt(
        &self,
        client: &Client,
        url: &str,
        file_bytes: &[u8],
    ) -> Result<(), StowError> {
        let boundary = format!("dicom_{}", uuid::Uuid::new_v4().simple());
        let mut body: Vec<u8> = Vec::with_capacity(file_bytes.len() + 128);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/dicom\r\n\r\n");
        body.extend_from_slice(file_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let content_type =
            format!("multipart/related; type=\"application/dicom\"; boundary=\"{boundary}\"");
        debug!(
            "STOW-RS POST {} ({} bytes payload, {} s timeout)",
            url,
            file_bytes.len(),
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
            .header("Content-Type", content_type)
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
            return Err(StowError::Fatal(format!("HTTP {status} {body_text}")));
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

    /// Fetch raw Part-10 bytes for a single instance, stripping multipart wrapper if present.
    fn fetch_instance_bytes(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
    ) -> Result<Vec<u8>, BackendError> {
        let suffix = format!(
            "studies/{study_instance_uid}/series/{series_instance_uid}/instances/{sop_instance_uid}"
        );
        let url = self.endpoint(&suffix);
        debug!("WADO-RS GET {url}");

        let resp = self
            .client
            .get(url.clone())
            .header("Accept", "application/dicom")
            .send()
            .map_err(|e| {
                error!("WADO-RS request failed for {url}: {e}");
                BackendError(format!("WADO-RS request failed for {url}: {e}"))
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            error!("WADO-RS HTTP {status} for {url}: {body}");
            return Err(BackendError(format!(
                "WADO-RS request failed for {url}: HTTP {status} {body}"
            )));
        }

        let bytes = resp
            .bytes()
            .map_err(|e| BackendError(format!("Could not read WADO-RS response body: {e}")))?
            .to_vec();

        debug!(
            "WADO-RS received {} bytes for sop={sop_instance_uid}",
            bytes.len()
        );
        if bytes.starts_with(b"--") {
            Ok(extract_first_multipart_body(&bytes).unwrap_or(bytes))
        } else {
            Ok(bytes)
        }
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
        MAX_TIMEOUT_ATTEMPTS, STOW_DRAIN_BACKOFF, STOW_RETRY_DELAYS_MS, STOW_TIMEOUT,
    };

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
}
