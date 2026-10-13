//! ImagingStudy caching and DICOMweb endpoint resolution for the FHIR
//! backend: parses Bundles, resolves each study's retrieval endpoint, and
//! caches both the raw ImagingStudy resource and the constructed
//! `DicomwebBackend` per resolved endpoint URL.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use super::FhirBackend;
use super::json::{DICOM_UID_SYSTEM, imaging_study_uid};
use crate::backend::BackendError;
use crate::backend::dicomweb::DicomwebBackend;
use crate::config::DicomWebConfig;

impl FhirBackend {
    /// Walk a Bundle and return ImagingStudy resources, a Reference→Patient
    /// lookup, and a Reference→Endpoint lookup.
    pub(super) fn split_bundle(bundle: &Value) -> BundleParts {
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
    pub(super) fn resolve_dicomweb_endpoint(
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
    pub(super) fn dicomweb_for_study(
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
            jwt_token: self.auth.jwt_token.clone(),
            tls_client_cert: self.auth.client_cert.clone(),
            tls_client_key: self.auth.client_key.clone(),
            query_on_connect: true,
            default_query: None,
            send_only: false,
            // Retrieval-only backend for WADO fetches through an
            // ImagingStudy.endpoint; nothing polls it for changes and nothing
            // browses it, so it has no tree to remember either.
            change_poll_secs: 0,
            archive_cache: crate::config::ArchiveCacheMode::Off,
            // Nothing sweeps it for RT bundles; the FHIR backend cannot ask.
            rt_metadata_query: crate::config::RtMetadataQuery::Off,
            // Built directly, never through `build_recording_backend`; the
            // FHIR connection's own decorator caches what it retrieves.
            instance_cache: false,
            instance_encoding: crate::config::InstanceEncoding::default(),
        }));
        cache.insert(url, Arc::clone(&backend));
        Ok(backend)
    }

    /// Fetch (or re-fetch) the ImagingStudy resource for the given DICOM UID,
    /// store it in `studies_cache` and (if resolvable) in `endpoint_cache`.
    pub(super) fn refresh_study_cache(
        &self,
        study_instance_uid: &str,
    ) -> Result<Value, BackendError> {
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

    pub(super) fn cached_imaging_study(&self, study_instance_uid: &str) -> Option<Value> {
        self.studies_cache
            .lock()
            .expect("studies cache poisoned")
            .get(study_instance_uid)
            .cloned()
    }
}

pub(super) struct BundleParts {
    pub(super) imaging_studies: Vec<Value>,
    pub(super) patients: HashMap<String, Value>,
    pub(super) endpoints: HashMap<String, Value>,
}
