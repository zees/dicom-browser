//! DICOMweb backend using QIDO-RS for queries and WADO-RS for retrieval.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use dicom_core::{DataDictionary, Tag};
use dicom_object::{DefaultDicomObject, OpenFileOptions, file::ReadPreamble};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::Value;
use log::{debug, error, info, warn};

use crate::dicomhelper::private_attributes::lookup_private_name;

use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, Series, Study,
    StudyQuery, is_rtstruct, is_rtplan, is_rtdose, is_image_modality,
};
use crate::config::DicomWebConfig;
use crate::backend::tls;

// ---------------------------------------------------------------------------
// OPTIONS / Capabilities (PS3.18 §8.9 / Annex H)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct ServiceCapabilities {
    #[allow(dead_code)] #[serde(default)] pub description: String,
    #[serde(rename = "mimeTypes", default)] pub mime_types: Vec<String>,
    #[serde(rename = "queryParameters", default)] pub query_parameters: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResourceCapabilities {
    #[serde(rename = "QIDO-RS")] pub qido_rs: Option<ServiceCapabilities>,
    #[serde(rename = "WADO-RS")] pub wado_rs: Option<ServiceCapabilities>,
    #[serde(rename = "STOW-RS")] pub stow_rs: Option<ServiceCapabilities>,
    #[serde(rename = "SEND-RS")] pub send_rs: Option<ServiceCapabilities>,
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
}

impl DicomwebBackend {
    pub fn new(config: DicomWebConfig) -> Self {
        let client = build_http_client(Duration::from_secs(30), config.jwt_token.as_deref());

        Self {
            base_url: config.address.trim_end_matches('/').to_owned(),
            client,
        }
    }

    fn endpoint(&self, suffix: &str) -> String {
        if suffix.is_empty() {
            self.base_url.clone()
        } else {
            format!("{}/{}", self.base_url, suffix.trim_start_matches('/'))
        }
    }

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
        let resp = self
            .client
            .get(request_url.clone())
            .send()
            .map_err(|e| {
                error!("QIDO-RS request failed for {request_url}: {e}");
                BackendError(format!("DICOMweb request failed for {url}: {e}{}", https_mismatch_hint(&url, &e)))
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
    if let Ok(resp) = client.get(&health_url).send() {
        if resp.status().is_success() {
            return Ok(format!("GET /health -> HTTP {}", resp.status().as_u16()));
        }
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
    Ok(CapabilitiesResult { allow_header, body, status })
}

fn reqwest_error_chain(e: &reqwest::Error) -> String {
    use std::error::Error as StdError;
    let mut msg = format!("{e}");
    let mut source: Option<&dyn StdError> = e.source();
    while let Some(s) = source {
        msg.push_str(&format!(" -> {s}"));
        source = s.source();
    }
    msg
}

/// Returns a hint when a plain-HTTP URL receives a transport-level failure,
/// which is a common symptom of sending HTTP to an HTTPS port.
fn https_mismatch_hint(url: &str, e: &reqwest::Error) -> &'static str {
    let is_http = url.trim_start().to_ascii_lowercase().starts_with("http://");
    let is_transport_error = !e.is_status() && !e.is_timeout() && !e.is_redirect() && !e.is_decode();
    if is_http && is_transport_error {
        " — server may require HTTPS (try changing http:// to https://)"
    } else {
        ""
    }
}

fn build_http_client(timeout: Duration, jwt_token: Option<&str>) -> Client {
    let mut builder = Client::builder().timeout(timeout);

    if let Some(token) = jwt_token.filter(|t| !t.is_empty()) {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(reqwest::header::AUTHORIZATION, value);
        }
        builder = builder.default_headers(headers);
    }

    match tls::load_reqwest_root_certificates() {
        Ok(extra_roots) => {
            let count = extra_roots.len();
            if count > 0 {
                builder = builder.tls_certs_merge(extra_roots);
                debug!("DICOMweb HTTP client: loaded {count} local TLS cert(s)");
            }
        }
        Err(e) => {
            warn!("DICOMweb HTTP client: failed to load local TLS certs: {e}");
        }
    }

    match builder.build() {
        Ok(client) => client,
        Err(e) => {
            error!("DICOMweb HTTP client build failed, falling back to defaults: {e:?}");
            Client::builder().timeout(timeout).build().unwrap_or_else(|_| Client::new())
        }
    }
}

impl DicomBackend for DicomwebBackend {
    fn name(&self) -> &str {
        &self.base_url
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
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
            datasets = self.send_json_query("studies", &common_params)?;
        } else {
            for (key, value) in query_terms {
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

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        debug!("QIDO-RS query_series: study={study_instance_uid}");
        let suffix = format!("studies/{study_instance_uid}/series");
        let datasets = self.send_json_query(&suffix, &[])?;
        info!("QIDO-RS query_series: {} series found for study={study_instance_uid}", datasets.len());
        Ok(datasets
            .into_iter()
            .map(|ds| Series {
                series_instance_uid: get_tag_str(&ds, "0020000E"),
                series_number: get_tag_str(&ds, "00200011"),
                modality: get_tag_str(&ds, "00080060"),
                series_description: get_tag_str(&ds, "0008103E"),
                instances: Vec::new(),
                attributes: collect_attributes(&ds),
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
        debug!("QIDO-RS query_instances: study={study_instance_uid} series={series_instance_uid} modality={modality}");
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
        info!("QIDO-RS query_instances: {} instances found for series={series_instance_uid}", datasets.len());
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
        let bytes = self.fetch_instance_bytes(study_instance_uid, series_instance_uid, sop_instance_uid)?;
        OpenFileOptions::new()
            .read_preamble(ReadPreamble::Auto)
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
                    let backend = DicomwebBackend { base_url: (*base_url).clone(), client };
                    backend.fetch_instance_bytes(&study_uid, &series_uid, &sop_uid)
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
                Ok(Ok(obj)) => { received += 1; on_instance(obj); }
                Ok(Err(e)) => {
                    error!("WADO-RS instance fetch failed for series={series_instance_uid}: {e}");
                    return Err(e);
                }
                Err(_) => return Err(BackendError("WADO-RS fetch thread panicked".to_owned())),
            }
        }
        info!("WADO-RS get_series_objects: {received}/{total} instances fetched for series={series_instance_uid}");
        Ok(())
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        info!("STOW-RS store_instance: {}", file_path.display());
        let file_bytes = std::fs::read(file_path)
            .map_err(|e| BackendError(format!("STOW-RS: read file: {e}")))?;
        self.stow_rs_bytes(file_bytes)
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        let sop = obj.meta().media_storage_sop_instance_uid().trim().to_owned();
        info!("STOW-RS store_instance_object: sop={sop}");
        let mut file_bytes: Vec<u8> = Vec::new();
        obj.write_all(&mut file_bytes)
            .map_err(|e| BackendError(format!("STOW-RS: serialize object: {e}")))?;
        self.stow_rs_bytes(file_bytes)
    }
}

impl DicomwebBackend {
    fn stow_rs_bytes(&self, file_bytes: Vec<u8>) -> Result<(), super::BackendError> {
        let boundary = format!("dicom_{}", uuid::Uuid::new_v4().simple());
        let mut body: Vec<u8> = Vec::with_capacity(file_bytes.len() + 128);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/dicom\r\n\r\n");
        body.extend_from_slice(&file_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let content_type = format!(
            "multipart/related; type=\"application/dicom\"; boundary=\"{boundary}\""
        );
        let url = self.endpoint("studies");
        debug!("STOW-RS POST {} ({} bytes payload)", url, file_bytes.len());
        let resp = self
            .client
            .post(&url)
            .header("Content-Type", content_type)
            .body(body)
            .send()
            .map_err(|e| {
                error!("STOW-RS request failed for {url}: {e}");
                super::BackendError(format!("STOW-RS request failed for {url}: {e}"))
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = resp.text().unwrap_or_default();
            error!("STOW-RS HTTP {status} for {url}: {body_text}");
            return Err(super::BackendError(format!(
                "STOW-RS failed for {url}: HTTP {status} {body_text}"
            )));
        }
        info!("STOW-RS complete: HTTP {} for {url}", resp.status().as_u16());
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

        debug!("WADO-RS received {} bytes for sop={sop_instance_uid}", bytes.len());
        if bytes.starts_with(b"--") {
            Ok(extract_first_multipart_body(&bytes).unwrap_or(bytes))
        } else {
            Ok(bytes)
        }
    }
}

fn get_tag_str(dataset: &Value, tag_hex: &str) -> String {
    dataset
        .as_object()
        .and_then(|obj| obj.get(tag_hex))
        .and_then(tag_value_to_string)
        .unwrap_or_default()
}

fn tag_value_to_string(tag_obj: &Value) -> Option<String> {
    let values = tag_obj.get("Value")?.as_array()?;
    let first = values.first()?;

    if let Some(s) = first.as_str() {
        return Some(s.to_owned());
    }

    if let Some(obj) = first.as_object() {
        // Person Name values are represented as nested objects.
        for key in ["Alphabetic", "Ideographic", "Phonetic"] {
            if let Some(s) = obj.get(key).and_then(Value::as_str) {
                if !s.is_empty() {
                    return Some(s.to_owned());
                }
            }
        }
        return Some(first.to_string());
    }

    if first.is_number() || first.is_boolean() {
        return Some(first.to_string());
    }

    None
}

fn collect_attributes(dataset: &Value) -> Vec<DicomAttribute> {
    let mut attrs = Vec::new();

    let Some(map) = dataset.as_object() else {
        return attrs;
    };

    let mut keys: Vec<&str> = map.keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();

    for key in keys {
        if key.len() != 8 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }

        let group = u16::from_str_radix(&key[0..4], 16).ok();
        let element = u16::from_str_radix(&key[4..8], 16).ok();
        let (group, element) = match (group, element) {
            (Some(g), Some(e)) => (g, e),
            _ => continue,
        };

        let tag = Tag(group, element);
        let tag_str = format!("({group:04X},{element:04X})");
        let name = dicom_dictionary_std::StandardDataDictionary
            .by_tag(tag)
            .map(|entry| entry.alias.to_owned())
            .or_else(|| lookup_private_name(tag))
            .unwrap_or_else(|| tag_str.clone());

        let value = map
            .get(key)
            .and_then(tag_value_to_string)
            .unwrap_or_default();

        attrs.push(DicomAttribute::new(&tag_str, &name, &value));
    }

    attrs
}

/// Extract the body of the first part from a multipart/related response.
/// The boundary is read from the first line of the body (e.g. `--DICOMwebBrokerBoundary`).
/// Returns `None` if parsing fails (caller should fall back to raw bytes).
fn extract_first_multipart_body(bytes: &[u8]) -> Option<Vec<u8>> {
    // First line is the boundary delimiter, e.g. "--DICOMwebBrokerBoundary\r\n"
    let first_crlf = bytes.windows(2).position(|w| w == b"\r\n")?;
    let delim_bytes = &bytes[..first_crlf]; // includes the leading "--"

    // Find the first boundary
    let start = bytes.windows(delim_bytes.len())
        .position(|w| w == delim_bytes)?;

    // Skip past it and the following \r\n
    let after_delim = start + delim_bytes.len();
    let rest = bytes.get(after_delim..)?;

    // Skip the part headers (ends with \r\n\r\n)
    let header_end = rest.windows(4).position(|w| w == b"\r\n\r\n")?;
    let body_start = after_delim + header_end + 4;

    // Find the next boundary to determine body end (\r\n + same delimiter)
    let body = bytes.get(body_start..)?;
    let next_delim: Vec<u8> = [b"\r\n", delim_bytes].concat();
    let body_len = body
        .windows(next_delim.len())
        .position(|w| w == next_delim.as_slice())
        .unwrap_or(body.len());

    Some(bytes[body_start..body_start + body_len].to_vec())
}
