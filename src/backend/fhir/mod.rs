//! FHIR backend.
//!
//! Queries Patient and ImagingStudy resources on a FHIR R4/R5 endpoint and
//! groups them into the browser's Patient/Study/Series/Instance tree. The
//! tree (series + instance level) is read directly from the ImagingStudy
//! resource; retrieval is delegated to a DICOMweb endpoint discovered via
//! `ImagingStudy.endpoint` (preferring `Endpoint.connectionType.code ==
//! "dicom-wado-rs"`).
//!
//! Authentication: the same JWT bearer token is sent both to the FHIR endpoint
//! and to the discovered DICOMweb endpoint.

pub mod updates;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dicom_object::DefaultDicomObject;
use log::{debug, error, info, warn};
use reqwest::blocking::Client;
use serde_json::Value;

use super::dicomweb::{
    DicomwebBackend,
    http::{build_http_client, https_mismatch_hint, reqwest_error_chain},
};
use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, QueryCancel, Series,
    Study, StudyQuery,
};
use crate::config::{DicomWebConfig, FhirConfig};

const DICOM_UID_SYSTEM: &str = "urn:dicom:uid";

pub struct FhirBackend {
    base_url: String,
    jwt_token: Option<String>,
    client: Client,
    /// Cached ImagingStudy resources keyed by StudyInstanceUID. Populated by
    /// `query_studies` and re-used by `query_series` / `query_instances`.
    studies_cache: Mutex<HashMap<String, Value>>,
    /// Resolved DICOMweb base URL per StudyInstanceUID.
    endpoint_cache: Mutex<HashMap<String, String>>,
    /// One reusable DICOMweb backend per resolved endpoint URL, so the HTTP/TLS
    /// client (and its warm connection pool) is built once per endpoint instead
    /// of once per retrieval.
    dicomweb_cache: Mutex<HashMap<String, Arc<DicomwebBackend>>>,
    /// Whether the server advertises `ImagingStudy:subject` in searchInclude.
    /// Probed lazily from /metadata on the first query.
    include_supported: Mutex<Option<bool>>,
}

impl FhirBackend {
    pub fn new(config: FhirConfig) -> Self {
        let client = build_http_client(Duration::from_secs(30), config.jwt_token.as_deref());
        Self {
            base_url: config.address.trim_end_matches('/').to_owned(),
            jwt_token: config.jwt_token,
            client,
            studies_cache: Mutex::new(HashMap::new()),
            endpoint_cache: Mutex::new(HashMap::new()),
            dicomweb_cache: Mutex::new(HashMap::new()),
            include_supported: Mutex::new(None),
        }
    }

    fn endpoint(&self, suffix: &str) -> String {
        if suffix.is_empty() {
            self.base_url.clone()
        } else {
            format!("{}/{}", self.base_url, suffix.trim_start_matches('/'))
        }
    }

    /// Issue a GET against the FHIR base URL with the supplied suffix and
    /// query params, returning the parsed JSON body.
    fn get_json(&self, suffix: &str, params: &[(String, String)]) -> Result<Value, BackendError> {
        self.get_json_timed(suffix, params, None)
    }

    /// [`Self::get_json`] with an optional per-request timeout override (used to
    /// bound the top-level query to the "Query Time-Out" deadline).
    fn get_json_timed(
        &self,
        suffix: &str,
        params: &[(String, String)],
        timeout: Option<Duration>,
    ) -> Result<Value, BackendError> {
        let url = self.endpoint(suffix);
        let mut request_url = reqwest::Url::parse(&url)
            .map_err(|e| BackendError(format!("Invalid FHIR URL {url}: {e}")))?;
        {
            let mut q = request_url.query_pairs_mut();
            for (k, v) in params {
                q.append_pair(k, v);
            }
        }
        debug!("FHIR GET {request_url}");
        let mut request = self
            .client
            .get(request_url.clone())
            .header("Accept", "application/fhir+json");
        if let Some(t) = timeout {
            request = request.timeout(t);
        }
        let resp = request.send().map_err(|e| {
            error!("FHIR request failed for {request_url}: {e}");
            BackendError(format!(
                "FHIR request failed for {url}: {e}{}",
                https_mismatch_hint(&url, &e)
            ))
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            error!("FHIR HTTP {status} for {request_url}: {body}");
            return Err(BackendError(format!(
                "FHIR request failed for {url}: HTTP {status} {body}"
            )));
        }

        resp.json::<Value>().map_err(|e| {
            error!("FHIR invalid JSON from {request_url}: {e}");
            BackendError(format!("Invalid FHIR JSON for {url}: {e}"))
        })
    }

    /// Issue a GET against an absolute URL, returning the parsed JSON body.
    fn get_json_url(&self, url: &str) -> Result<Value, BackendError> {
        self.get_json_url_timed(url, None)
    }

    /// [`Self::get_json_url`] with an optional per-request timeout override.
    fn get_json_url_timed(
        &self,
        url: &str,
        timeout: Option<Duration>,
    ) -> Result<Value, BackendError> {
        debug!("FHIR GET {url}");
        let mut request = self
            .client
            .get(url)
            .header("Accept", "application/fhir+json");
        if let Some(t) = timeout {
            request = request.timeout(t);
        }
        let resp = request.send().map_err(|e| {
            BackendError(format!(
                "FHIR request failed for {url}: {e}{}",
                https_mismatch_hint(url, &e)
            ))
        })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            return Err(BackendError(format!(
                "FHIR request failed for {url}: HTTP {status} {body}"
            )));
        }
        resp.json::<Value>()
            .map_err(|e| BackendError(format!("Invalid FHIR JSON for {url}: {e}")))
    }

    /// Check the CapabilityStatement to see whether the server advertises
    /// `ImagingStudy:subject` (or `ImagingStudy:*`) in `searchInclude`.
    /// Falls back to `true` if /metadata is unreachable or the field is absent,
    /// so we attempt `_include` optimistically.
    fn probe_include_support(&self) -> bool {
        match self.get_json("metadata", &[]) {
            Ok(cap) => {
                let supported = cap
                    .get("rest")
                    .and_then(Value::as_array)
                    .map(|rest| {
                        rest.iter().any(|r| {
                            r.get("resource")
                                .and_then(Value::as_array)
                                .map(|resources| {
                                    resources.iter().any(|res| {
                                        res.get("type").and_then(Value::as_str)
                                            == Some("ImagingStudy")
                                            && res
                                                .get("searchInclude")
                                                .and_then(Value::as_array)
                                                .map(|si| {
                                                    si.iter().any(|s| {
                                                        matches!(
                                                            s.as_str(),
                                                            Some("ImagingStudy:subject")
                                                                | Some("ImagingStudy:*")
                                                        )
                                                    })
                                                })
                                                .unwrap_or(false)
                                    })
                                })
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false);
                info!("FHIR capability: ImagingStudy _include supported={supported}");
                supported
            }
            Err(e) => {
                warn!(
                    "FHIR: could not read CapabilityStatement: {e}; assuming _include is supported"
                );
                true
            }
        }
    }

    fn supports_include(&self) -> bool {
        let cached = *self
            .include_supported
            .lock()
            .expect("include_supported poisoned");
        if let Some(v) = cached {
            return v;
        }
        let result = self.probe_include_support();
        *self
            .include_supported
            .lock()
            .expect("include_supported poisoned") = Some(result);
        result
    }

    /// Walk a Bundle and return ImagingStudy resources, a Reference→Patient
    /// lookup, and a Reference→Endpoint lookup.
    fn split_bundle(bundle: &Value) -> BundleParts {
        let mut imaging_studies: Vec<Value> = Vec::new();
        let mut patients: HashMap<String, Value> = HashMap::new();
        let mut endpoints: HashMap<String, Value> = HashMap::new();

        let entries = bundle
            .get("entry")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for entry in entries {
            let full_url = entry
                .get("fullUrl")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let Some(resource) = entry.get("resource") else {
                continue;
            };
            let rtype = resource
                .get("resourceType")
                .and_then(Value::as_str)
                .unwrap_or("");
            let id = resource
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            match rtype {
                "ImagingStudy" => imaging_studies.push(resource.clone()),
                "Patient" => {
                    if !id.is_empty() {
                        patients.insert(format!("Patient/{id}"), resource.clone());
                    }
                    if let Some(url) = full_url.clone() {
                        patients.insert(url, resource.clone());
                    }
                }
                "Endpoint" => {
                    if !id.is_empty() {
                        endpoints.insert(format!("Endpoint/{id}"), resource.clone());
                    }
                    if let Some(url) = full_url {
                        endpoints.insert(url, resource.clone());
                    }
                }
                _ => {}
            }
        }
        BundleParts {
            imaging_studies,
            patients,
            endpoints,
        }
    }

    /// Locate an ImagingStudy's DICOMweb endpoint URL.
    ///
    /// Looks up `ImagingStudy.endpoint` references against the included
    /// Endpoint resources and picks the first one whose `connectionType.code`
    /// is `dicom-wado-rs`, falling back to the first http(s) endpoint.
    fn resolve_dicomweb_endpoint(
        imaging_study: &Value,
        endpoints: &HashMap<String, Value>,
    ) -> Option<String> {
        let refs = imaging_study
            .get("endpoint")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut http_fallback: Option<String> = None;
        for r in refs {
            let Some(reference) = r.get("reference").and_then(Value::as_str) else {
                continue;
            };
            // Some servers put the DICOMweb URL directly in the reference field
            // instead of referencing an Endpoint resource.
            if reference.starts_with("http://") || reference.starts_with("https://") {
                if http_fallback.is_none() {
                    http_fallback = Some(reference.to_owned());
                }
                continue;
            }
            let Some(endpoint) = endpoints.get(reference) else {
                continue;
            };
            let address = endpoint
                .get("address")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            if address.is_empty() {
                continue;
            }
            let code = endpoint
                .get("connectionType")
                .and_then(|ct| {
                    // R5 makes connectionType a list; R4 is a single Coding.
                    if ct.is_array() {
                        ct.as_array().and_then(|a| a.first())
                    } else {
                        Some(ct)
                    }
                })
                .and_then(|ct| ct.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if code.eq_ignore_ascii_case("dicom-wado-rs") {
                return Some(address);
            }
            if http_fallback.is_none()
                && (address.starts_with("http://") || address.starts_with("https://"))
            {
                http_fallback = Some(address);
            }
        }
        http_fallback
    }

    /// Return the DicomwebBackend for the study's resolved retrieval endpoint,
    /// sharing this backend's JWT token. Backends are cached per endpoint URL
    /// so the HTTP/TLS client and its connection pool are reused across
    /// retrievals.
    fn dicomweb_for_study(
        &self,
        study_instance_uid: &str,
    ) -> Result<Arc<DicomwebBackend>, BackendError> {
        let url = {
            let cache = self.endpoint_cache.lock().expect("endpoint cache poisoned");
            cache.get(study_instance_uid).cloned()
        };
        let url = match url {
            Some(u) => u,
            None => {
                self.refresh_study_cache(study_instance_uid)?;
                self.endpoint_cache
                    .lock()
                    .expect("endpoint cache poisoned")
                    .get(study_instance_uid)
                    .cloned()
                    .ok_or_else(|| BackendError(format!(
                        "FHIR: ImagingStudy {study_instance_uid} has no usable DICOMweb endpoint"
                    )))?
            }
        };
        let mut cache = self.dicomweb_cache.lock().expect("dicomweb cache poisoned");
        if let Some(backend) = cache.get(&url) {
            return Ok(Arc::clone(backend));
        }
        let backend = Arc::new(DicomwebBackend::new(DicomWebConfig {
            name: None,
            address: url.clone(),
            jwt_token: self.jwt_token.clone(),
            query_on_connect: true,
        }));
        cache.insert(url, Arc::clone(&backend));
        Ok(backend)
    }

    /// Fetch (or re-fetch) the ImagingStudy resource for the given DICOM UID,
    /// store it in `studies_cache` and (if resolvable) in `endpoint_cache`.
    fn refresh_study_cache(&self, study_instance_uid: &str) -> Result<Value, BackendError> {
        let identifier = format!("{DICOM_UID_SYSTEM}|{study_instance_uid}");
        let mut params = vec![("identifier".to_owned(), identifier)];
        if self.supports_include() {
            params.push(("_include".to_owned(), "ImagingStudy:endpoint".to_owned()));
        }
        let bundle = self.get_json("ImagingStudy", &params)?;
        let parts = Self::split_bundle(&bundle);
        let imaging_study = parts
            .imaging_studies
            .into_iter()
            .find(|s| imaging_study_uid(s).as_deref() == Some(study_instance_uid))
            .ok_or_else(|| {
                BackendError(format!(
                    "FHIR: ImagingStudy with StudyInstanceUID {study_instance_uid} not found"
                ))
            })?;
        self.studies_cache
            .lock()
            .expect("studies cache poisoned")
            .insert(study_instance_uid.to_owned(), imaging_study.clone());
        if let Some(endpoint_url) =
            Self::resolve_dicomweb_endpoint(&imaging_study, &parts.endpoints)
        {
            self.endpoint_cache
                .lock()
                .expect("endpoint cache poisoned")
                .insert(study_instance_uid.to_owned(), endpoint_url);
        }
        Ok(imaging_study)
    }

    fn cached_imaging_study(&self, study_instance_uid: &str) -> Option<Value> {
        self.studies_cache
            .lock()
            .expect("studies cache poisoned")
            .get(study_instance_uid)
            .cloned()
    }
}

struct BundleParts {
    imaging_studies: Vec<Value>,
    patients: HashMap<String, Value>,
    endpoints: HashMap<String, Value>,
}

/// Test reachability of a FHIR endpoint by fetching its CapabilityStatement.
pub fn echo(config: &FhirConfig) -> Result<String, String> {
    let base = config.address.trim_end_matches('/');
    let client = build_http_client(Duration::from_secs(10), config.jwt_token.as_deref());
    let url = format!("{base}/metadata");
    match client
        .get(&url)
        .header("Accept", "application/fhir+json")
        .send()
    {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() {
                let body = resp.json::<Value>().ok();
                let version = body
                    .as_ref()
                    .and_then(|v| v.get("fhirVersion"))
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let software = body
                    .as_ref()
                    .and_then(|v| v.get("software"))
                    .and_then(|v| v.get("name"))
                    .and_then(Value::as_str);
                let summary = match software {
                    Some(s) => format!("FHIR {version} ({s})"),
                    None => format!("FHIR {version}"),
                };
                Ok(summary)
            } else {
                Err(format!("GET /metadata -> HTTP {}", status.as_u16()))
            }
        }
        Err(e) => {
            let detail = reqwest_error_chain(&e);
            let hint = https_mismatch_hint(base, &e);
            warn!("FHIR echo failed for {base}: {detail}");
            Err(format!("Connection failed: {detail}{hint}"))
        }
    }
}

impl DicomBackend for FhirBackend {
    fn name(&self) -> &str {
        &self.base_url
    }

    fn fhir_imaging_study(&self, study_instance_uid: &str) -> Option<Value> {
        self.cached_imaging_study(study_instance_uid)
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_cancellable(query, &QueryCancel::none(), &mut |_, _, _| {})
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        _on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        debug!("FHIR query_studies: {}", self.base_url);
        if query.study_description.is_some() {
            // No standard FHIR search parameter for StudyDescription; skip it
            // silently rather than error.
            debug!("FHIR query_studies: ignoring study_description filter (no FHIR search param)");
        }

        let mut common_params: Vec<(String, String)> = Vec::new();
        if let Some(f) = &query.date_from
            && let Some(d) = fhir_date(f)
        {
            common_params.push(("started".to_owned(), format!("ge{d}")));
        }
        if let Some(t) = &query.date_to
            && let Some(d) = fhir_date(t)
        {
            common_params.push(("started".to_owned(), format!("le{d}")));
        }
        if let Some(v) = &query.modality {
            common_params.push(("modality".to_owned(), v.clone()));
        }
        if let Some(v) = &query.accession_number {
            common_params.push(("identifier".to_owned(), v.clone()));
        }
        // Only include the subject (Patient); endpoints are resolved lazily
        // via refresh_study_cache to avoid sending duplicate _include params,
        // which some servers reject with 400.
        let use_include = self.supports_include();
        if use_include {
            common_params.push(("_include".to_owned(), "ImagingStudy:subject".to_owned()));
        }

        let name_term = query
            .patient_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_matches('*').to_owned());
        let id_term = query
            .patient_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let query_terms: Vec<(String, String)> = match (name_term, id_term) {
            (Some(name), Some(id)) => vec![
                ("patient.name".to_owned(), name),
                ("patient.identifier".to_owned(), id),
            ],
            (Some(term), None) => vec![
                ("patient.name".to_owned(), term.clone()),
                ("patient.identifier".to_owned(), term),
            ],
            (None, Some(id)) => vec![("patient.identifier".to_owned(), id)],
            (None, None) => Vec::new(),
        };

        let mut studies_collected: Vec<Value> = Vec::new();
        let mut patients_collected: HashMap<String, Value> = HashMap::new();
        let mut endpoints_collected: HashMap<String, Value> = HashMap::new();
        let mut seen_study_uids: HashSet<String> = HashSet::new();

        let process_bundle = |bundle: Value,
                              studies_collected: &mut Vec<Value>,
                              patients_collected: &mut HashMap<String, Value>,
                              endpoints_collected: &mut HashMap<String, Value>,
                              seen_study_uids: &mut HashSet<String>| {
            let parts = Self::split_bundle(&bundle);
            patients_collected.extend(parts.patients);
            endpoints_collected.extend(parts.endpoints);
            for study in parts.imaging_studies {
                let Some(uid) = imaging_study_uid(&study) else {
                    continue;
                };
                if seen_study_uids.insert(uid) {
                    studies_collected.push(study);
                }
            }
        };

        if query_terms.is_empty() {
            cancel.check()?;
            let bundle = self.get_json_timed("ImagingStudy", &common_params, cancel.remaining())?;
            process_bundle(
                bundle,
                &mut studies_collected,
                &mut patients_collected,
                &mut endpoints_collected,
                &mut seen_study_uids,
            );
        } else {
            for (k, v) in query_terms {
                cancel.check()?;
                let mut params = common_params.clone();
                params.push((k, v));
                let bundle = self.get_json_timed("ImagingStudy", &params, cancel.remaining())?;
                process_bundle(
                    bundle,
                    &mut studies_collected,
                    &mut patients_collected,
                    &mut endpoints_collected,
                    &mut seen_study_uids,
                );
            }
        }

        // When _include is not supported, fetch each unique Patient reference directly.
        if !use_include {
            let unique_refs: Vec<String> = studies_collected
                .iter()
                .filter_map(|s| {
                    s.get("subject")
                        .and_then(|sub| sub.get("reference"))
                        .and_then(Value::as_str)
                        .filter(|r| !r.is_empty())
                        .map(str::to_owned)
                })
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            for reference in unique_refs {
                cancel.check()?;
                let url = if reference.starts_with("http://") || reference.starts_with("https://") {
                    reference.clone()
                } else {
                    self.endpoint(&reference)
                };
                match self.get_json_url_timed(&url, cancel.remaining()) {
                    Ok(patient) => {
                        let id = patient
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        if !id.is_empty() {
                            patients_collected.insert(format!("Patient/{id}"), patient.clone());
                        }
                        patients_collected.insert(reference, patient);
                    }
                    Err(e) => warn!("FHIR: could not fetch patient {url}: {e}"),
                }
            }
        }

        // Cache included resources for later retrieval requests.
        {
            let mut studies_cache = self.studies_cache.lock().expect("studies cache poisoned");
            let mut endpoint_cache = self.endpoint_cache.lock().expect("endpoint cache poisoned");
            for study in &studies_collected {
                let Some(uid) = imaging_study_uid(study) else {
                    continue;
                };
                studies_cache.insert(uid.clone(), study.clone());
                if let Some(endpoint_url) =
                    Self::resolve_dicomweb_endpoint(study, &endpoints_collected)
                {
                    endpoint_cache.insert(uid, endpoint_url);
                }
            }
        }

        let mut grouped: BTreeMap<String, Patient> = BTreeMap::new();
        for imaging_study in studies_collected {
            let subject_ref = imaging_study
                .get("subject")
                .and_then(|s| s.get("reference"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_default();
            let patient_resource = if subject_ref.is_empty() {
                None
            } else {
                patients_collected.get(&subject_ref).cloned()
            };
            let (patient_id, patient_name, birth_date, sex) =
                patient_demographics(patient_resource.as_ref());

            let study = Study {
                study_instance_uid: imaging_study_uid(&imaging_study).unwrap_or_default(),
                study_date: imaging_study_date(&imaging_study),
                study_description: imaging_study
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                accession_number: imaging_study_accession(&imaging_study),
                series: Vec::new(),
                attributes: imaging_study_attributes(&imaging_study),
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
        info!("FHIR query_studies: {} patient(s) found", patients.len());
        Ok(patients)
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        debug!("FHIR query_series: study={study_instance_uid}");
        let imaging_study = match self.cached_imaging_study(study_instance_uid) {
            Some(v) => v,
            None => self.refresh_study_cache(study_instance_uid)?,
        };
        let series_array = imaging_study
            .get("series")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let series: Vec<Series> = series_array
            .into_iter()
            .map(|s| Series {
                series_instance_uid: s
                    .get("uid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                series_number: s
                    .get("number")
                    .map(|n| match n {
                        Value::Number(n) => n.to_string(),
                        Value::String(s) => s.clone(),
                        _ => String::new(),
                    })
                    .unwrap_or_default(),
                modality: series_modality(&s),
                series_description: s
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                series_date: String::new(),
                series_time: String::new(),
                instances: Vec::new(),
                attributes: series_attributes(&s),
                number_of_series_related_instances: s
                    .get("numberOfInstances")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize),
                load_state: LoadState::NotLoaded,
            })
            .collect();
        info!(
            "FHIR query_series: {} series found for study={study_instance_uid}",
            series.len()
        );
        Ok(series)
    }

    fn query_instances(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        _modality: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        debug!("FHIR query_instances: study={study_instance_uid} series={series_instance_uid}");
        let imaging_study = match self.cached_imaging_study(study_instance_uid) {
            Some(v) => v,
            None => self.refresh_study_cache(study_instance_uid)?,
        };

        let find_series = |imaging_study: &Value| -> Option<Value> {
            imaging_study
                .get("series")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|s| s.get("uid").and_then(Value::as_str) == Some(series_instance_uid))
                        .cloned()
                })
        };

        let series_value = match find_series(&imaging_study) {
            Some(s) if s.get("instance").and_then(Value::as_array).is_some() => s,
            // Instance list absent in the cached (summary) resource.
            // Do a direct read by FHIR resource ID — search endpoints return
            // summaries, but a direct GET /ImagingStudy/{id} returns the full resource.
            _ => {
                let fhir_id = imaging_study
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BackendError(format!(
                        "FHIR: ImagingStudy {study_instance_uid} has no resource id for direct read"
                    )))?;
                debug!("FHIR query_instances: fetching full resource ImagingStudy/{fhir_id}");
                let url = self.endpoint(&format!("ImagingStudy/{fhir_id}"));
                let full = self.get_json_url(&url)?;
                self.studies_cache
                    .lock()
                    .expect("studies cache poisoned")
                    .insert(study_instance_uid.to_owned(), full.clone());
                find_series(&full).ok_or_else(|| {
                    BackendError(format!(
                        "FHIR: series {series_instance_uid} not found in study {study_instance_uid}"
                    ))
                })?
            }
        };

        let instances_array = series_value
            .get("instance")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let instances: Vec<Instance> = instances_array
            .into_iter()
            .map(|inst| Instance {
                sop_instance_uid: inst
                    .get("uid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                sop_class_uid: inst
                    .get("sopClass")
                    .and_then(|c| c.get("code"))
                    .and_then(Value::as_str)
                    .map(strip_dicom_uid_prefix)
                    .unwrap_or_default(),
                instance_number: inst
                    .get("number")
                    .map(|n| match n {
                        Value::Number(n) => n.to_string(),
                        Value::String(s) => s.clone(),
                        _ => String::new(),
                    })
                    .unwrap_or_default(),
                attributes: instance_attributes(&inst),
            })
            .collect();
        info!(
            "FHIR query_instances: {} instances found for series={series_instance_uid}",
            instances.len()
        );
        Ok(instances)
    }

    fn get_instance_object(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        let backend = self.dicomweb_for_study(study_instance_uid)?;
        backend.get_instance_object(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )
    }

    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
        stop_tag: dicom_core::Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        let backend = self.dicomweb_for_study(study_instance_uid)?;
        backend.get_instance_object_until(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
            stop_tag,
        )
    }

    fn get_series_objects(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let backend = self.dicomweb_for_study(study_instance_uid)?;
        backend.get_series_objects(study_instance_uid, series_instance_uid, on_instance)
    }

    fn store_instance(&self, _file_path: &std::path::Path) -> Result<(), BackendError> {
        Err(BackendError(
            "FHIR backend does not support store; configure a DICOMweb destination instead"
                .to_owned(),
        ))
    }

    fn store_instance_object(&self, _obj: &DefaultDicomObject) -> Result<(), BackendError> {
        Err(BackendError(
            "FHIR backend does not support store; configure a DICOMweb destination instead"
                .to_owned(),
        ))
    }
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

fn imaging_study_uid(study: &Value) -> Option<String> {
    let identifiers = study.get("identifier").and_then(Value::as_array)?;
    for ident in identifiers {
        let system = ident.get("system").and_then(Value::as_str).unwrap_or("");
        if !system.eq_ignore_ascii_case(DICOM_UID_SYSTEM) {
            continue;
        }
        let value = ident.get("value").and_then(Value::as_str)?;
        return Some(strip_dicom_uid_prefix(value));
    }
    // Fallback: first identifier value if no urn:dicom:uid system tag.
    identifiers
        .first()
        .and_then(|i| i.get("value").and_then(Value::as_str))
        .map(strip_dicom_uid_prefix)
}

fn imaging_study_date(study: &Value) -> String {
    let started = study
        .get("started")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    // Convert FHIR datetime "YYYY-MM-DDThh:mm:ss..." → DICOM DA "YYYYMMDD".
    if started.len() >= 10 && started.as_bytes()[4] == b'-' && started.as_bytes()[7] == b'-' {
        let mut da = String::with_capacity(8);
        da.push_str(&started[0..4]);
        da.push_str(&started[5..7]);
        da.push_str(&started[8..10]);
        da
    } else {
        started
    }
}

fn imaging_study_accession(study: &Value) -> String {
    let Some(identifiers) = study.get("identifier").and_then(Value::as_array) else {
        return String::new();
    };
    for ident in identifiers {
        let code = ident
            .get("type")
            .and_then(|t| t.get("coding"))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if code.eq_ignore_ascii_case("ACSN") {
            return ident
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
        }
    }
    String::new()
}

fn imaging_study_attributes(study: &Value) -> Vec<DicomAttribute> {
    let mut attrs = Vec::new();
    let uid = imaging_study_uid(study).unwrap_or_default();
    attrs.push(DicomAttribute::new(
        "(0020,000D)",
        "Study Instance UID",
        &uid,
    ));
    attrs.push(DicomAttribute::new(
        "(0008,0020)",
        "Study Date",
        &imaging_study_date(study),
    ));
    let desc = study
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    attrs.push(DicomAttribute::new(
        "(0008,1030)",
        "Study Description",
        &desc,
    ));
    attrs.push(DicomAttribute::new(
        "(0008,0050)",
        "Accession Number",
        &imaging_study_accession(study),
    ));
    if let Some(num) = study.get("numberOfSeries").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,1206)",
            "Number of Study Related Series",
            &num.to_string(),
        ));
    }
    if let Some(num) = study.get("numberOfInstances").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,1208)",
            "Number of Study Related Instances",
            &num.to_string(),
        ));
    }
    attrs
}

fn series_modality(series: &Value) -> String {
    // R4: series.modality is a Coding; R5: a CodeableConcept (object with coding[]).
    let modality = series.get("modality");
    if let Some(code) = modality.and_then(|m| m.get("code")).and_then(Value::as_str) {
        return code.to_owned();
    }
    if let Some(code) = modality
        .and_then(|m| m.get("coding"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
    {
        return code.to_owned();
    }
    String::new()
}

fn series_attributes(series: &Value) -> Vec<DicomAttribute> {
    let mut attrs = Vec::new();
    let uid = series.get("uid").and_then(Value::as_str).unwrap_or("");
    attrs.push(DicomAttribute::new(
        "(0020,000E)",
        "Series Instance UID",
        uid,
    ));
    attrs.push(DicomAttribute::new(
        "(0008,0060)",
        "Modality",
        &series_modality(series),
    ));
    if let Some(num) = series.get("number").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,0011)",
            "Series Number",
            &num.to_string(),
        ));
    }
    let desc = series
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    attrs.push(DicomAttribute::new(
        "(0008,103E)",
        "Series Description",
        desc,
    ));
    if let Some(num) = series.get("numberOfInstances").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,1209)",
            "Number of Series Related Instances",
            &num.to_string(),
        ));
    }
    if let Some(body_site) = series
        .get("bodySite")
        .and_then(|b| b.get("display"))
        .and_then(Value::as_str)
    {
        attrs.push(DicomAttribute::new(
            "(0018,0015)",
            "Body Part Examined",
            body_site,
        ));
    }
    attrs
}

fn instance_attributes(inst: &Value) -> Vec<DicomAttribute> {
    let mut attrs = Vec::new();
    let uid = inst.get("uid").and_then(Value::as_str).unwrap_or("");
    attrs.push(DicomAttribute::new("(0008,0018)", "SOP Instance UID", uid));
    let sop_class = inst
        .get("sopClass")
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
        .map(strip_dicom_uid_prefix)
        .unwrap_or_default();
    attrs.push(DicomAttribute::new(
        "(0008,0016)",
        "SOP Class UID",
        &sop_class,
    ));
    if let Some(num) = inst.get("number").and_then(Value::as_u64) {
        attrs.push(DicomAttribute::new(
            "(0020,0013)",
            "Instance Number",
            &num.to_string(),
        ));
    }
    if let Some(title) = inst.get("title").and_then(Value::as_str) {
        attrs.push(DicomAttribute::new("(0008,0008)", "Image Type", title));
    }
    attrs
}

fn patient_demographics(patient: Option<&Value>) -> (String, String, String, String) {
    let Some(p) = patient else {
        return (String::new(), String::new(), String::new(), String::new());
    };
    let patient_id = p
        .get("identifier")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|i| i.get("value"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let patient_name = p
        .get("name")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .map(format_human_name)
        .unwrap_or_default();
    let birth_date = p
        .get("birthDate")
        .and_then(Value::as_str)
        .map(fhir_date_to_da)
        .unwrap_or_default();
    let sex = p
        .get("gender")
        .and_then(Value::as_str)
        .map(|g| match g.to_ascii_lowercase().as_str() {
            "male" => "M".to_owned(),
            "female" => "F".to_owned(),
            "other" => "O".to_owned(),
            _ => String::new(),
        })
        .unwrap_or_default();
    (patient_id, patient_name, birth_date, sex)
}

fn format_human_name(name: &Value) -> String {
    let family = name.get("family").and_then(Value::as_str).unwrap_or("");
    let given = name
        .get("given")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<&str>>()
                .join(" ")
        })
        .unwrap_or_default();
    if family.is_empty() && given.is_empty() {
        name.get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    } else if given.is_empty() {
        family.to_owned()
    } else {
        format!("{family}^{given}")
    }
}

fn fhir_date_to_da(d: &str) -> String {
    if d.len() >= 10 && d.as_bytes().get(4) == Some(&b'-') && d.as_bytes().get(7) == Some(&b'-') {
        format!("{}{}{}", &d[0..4], &d[5..7], &d[8..10])
    } else {
        d.to_owned()
    }
}

fn fhir_date(d: &str) -> Option<String> {
    let d = d.trim();
    if d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{}-{}-{}", &d[0..4], &d[4..6], &d[6..8]))
    } else if !d.is_empty() {
        Some(d.to_owned())
    } else {
        None
    }
}

fn strip_dicom_uid_prefix(s: &str) -> String {
    s.strip_prefix("urn:oid:")
        .or_else(|| s.strip_prefix("urn:dicom:uid:"))
        .unwrap_or(s)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FhirConfig;

    /// Studies resolving to the same endpoint URL must share one cached
    /// `DicomwebBackend` (and thus one HTTP/TLS client); a different endpoint
    /// gets its own.
    #[test]
    fn dicomweb_backend_is_cached_per_endpoint() {
        let backend = FhirBackend::new(FhirConfig::new("http://fhir.example/fhir"));
        {
            let mut cache = backend.endpoint_cache.lock().unwrap();
            cache.insert("1.2.3".to_owned(), "http://pacs.example/wado".to_owned());
            cache.insert("4.5.6".to_owned(), "http://pacs.example/wado".to_owned());
            cache.insert("7.8.9".to_owned(), "http://other.example/wado".to_owned());
        }

        let a1 = backend.dicomweb_for_study("1.2.3").unwrap();
        let a2 = backend.dicomweb_for_study("1.2.3").unwrap();
        let b = backend.dicomweb_for_study("4.5.6").unwrap();
        let c = backend.dicomweb_for_study("7.8.9").unwrap();

        assert!(Arc::ptr_eq(&a1, &a2), "same study must reuse the backend");
        assert!(
            Arc::ptr_eq(&a1, &b),
            "studies sharing an endpoint must reuse the backend"
        );
        assert!(
            !Arc::ptr_eq(&a1, &c),
            "distinct endpoints must get distinct backends"
        );
    }
}
