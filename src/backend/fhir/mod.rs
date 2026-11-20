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

mod cache;
mod client;
mod json;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use dicom_object::DefaultDicomObject;
use log::{debug, info, warn};
use reqwest::blocking::Client;
use serde_json::Value;

pub use client::echo;
use json::{
    fhir_date, imaging_study_accession, imaging_study_attributes, imaging_study_date,
    imaging_study_uid, instance_attributes, patient_demographics, series_attributes,
    series_modality, strip_dicom_uid_prefix,
};

use super::dicomweb::DicomwebBackend;
use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, QueryCancel, Series,
    Study, StudyQuery, StudyQueryObserver,
};

pub struct FhirBackend {
    base_url: String,
    /// Credentials for this connection, reused when spawning the DICOMweb
    /// backend for an endpoint discovered through `ImagingStudy.endpoint`.
    auth: crate::backend::dicomweb::http::HttpAuth,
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

/// Upper bound on `next` links followed per search — a guard against a server
/// that pages forever, not a limit anyone should reach.
const FHIR_MAX_PAGES: usize = 1000;

/// What the pages of an `ImagingStudy` search have produced so far.
#[derive(Default)]
struct SearchPages {
    /// Unique by StudyInstanceUID, in arrival order.
    studies: Vec<Value>,
    patients: HashMap<String, Value>,
    endpoints: HashMap<String, Value>,
    seen: HashSet<String>,
}

impl SearchPages {
    /// Add one search-result bundle; new studies are appended to `studies`.
    fn absorb(&mut self, bundle: &Value) {
        let parts = FhirBackend::split_bundle(bundle);
        self.patients.extend(parts.patients);
        self.endpoints.extend(parts.endpoints);
        for study in parts.imaging_studies {
            let Some(uid) = imaging_study_uid(&study) else {
                continue;
            };
            if self.seen.insert(uid) {
                self.studies.push(study);
            }
        }
    }
}

/// `Bundle.link[relation = "next"].url`, if the server has another page.
fn bundle_next_link(bundle: &Value) -> Option<String> {
    bundle
        .get("link")?
        .as_array()?
        .iter()
        .find(|l| l.get("relation").and_then(Value::as_str) == Some("next"))?
        .get("url")?
        .as_str()
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
}

/// Group `ImagingStudy` resources into patients, taking demographics from the
/// subject resources in `patients` — by Patient ID, or by name when the ID is
/// empty.
fn group_imaging_studies(studies: &[Value], patients: &HashMap<String, Value>) -> Vec<Patient> {
    let mut grouped: BTreeMap<String, Patient> = BTreeMap::new();
    for imaging_study in studies {
        let subject_ref = imaging_study
            .get("subject")
            .and_then(|s| s.get("reference"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let patient_resource = if subject_ref.is_empty() {
            None
        } else {
            patients.get(subject_ref)
        };
        let (patient_id, patient_name, birth_date, sex) = patient_demographics(patient_resource);

        let study = Study {
            study_instance_uid: imaging_study_uid(imaging_study).unwrap_or_default(),
            study_date: imaging_study_date(imaging_study),
            study_description: imaging_study
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            accession_number: imaging_study_accession(imaging_study),
            series: Vec::new(),
            attributes: imaging_study_attributes(imaging_study),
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

impl FhirBackend {
    /// Without `_include` support, fetch the subject Patient of each study
    /// directly — only those not already known, so paging does not refetch.
    fn fetch_subjects(
        &self,
        studies: &[Value],
        patients: &mut HashMap<String, Value>,
        cancel: &QueryCancel,
    ) -> Result<(), BackendError> {
        let unique_refs: HashSet<String> = studies
            .iter()
            .filter_map(|s| {
                s.get("subject")
                    .and_then(|sub| sub.get("reference"))
                    .and_then(Value::as_str)
                    .filter(|r| !r.is_empty() && !patients.contains_key(*r))
                    .map(str::to_owned)
            })
            .collect();
        for reference in unique_refs {
            cancel.check()?;
            let url = if reference.starts_with("http://") || reference.starts_with("https://") {
                reference.clone()
            } else {
                self.endpoint(&reference)
            };
            match self.get_json_url(&url) {
                Ok(patient) => {
                    let id = patient
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if !id.is_empty() {
                        patients.insert(format!("Patient/{id}"), patient.clone());
                    }
                    patients.insert(reference, patient);
                }
                Err(e) => warn!("FHIR: could not fetch patient {url}: {e}"),
            }
        }
        Ok(())
    }

    /// Cache studies and their resolved DICOMweb endpoints for later retrieval
    /// requests.
    fn cache_studies(&self, studies: &[Value], endpoints: &HashMap<String, Value>) {
        let mut studies_cache = self.studies_cache.lock().expect("studies cache poisoned");
        let mut endpoint_cache = self.endpoint_cache.lock().expect("endpoint cache poisoned");
        for study in studies {
            let Some(uid) = imaging_study_uid(study) else {
                continue;
            };
            studies_cache.insert(uid.clone(), study.clone());
            if let Some(endpoint_url) = Self::resolve_dicomweb_endpoint(study, endpoints) {
                endpoint_cache.insert(uid, endpoint_url);
            }
        }
    }

    /// Batch retrieve, metered when `meter` is given. Every item in one batch
    /// must resolve through the same study's DICOMweb endpoint; group by study
    /// so a mixed batch still works. Grouping renumbers the items, so each
    /// outcome is re-pointed at the caller's original slice — `item` and
    /// `index` stay meaningful there.
    fn retrieve_by_study(
        &self,
        items: &[crate::backend::InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        meter: Option<&crate::backend::TransferMeter>,
        on_instance: &mut dyn FnMut(crate::backend::RetrieveOutcome),
    ) -> Result<(), BackendError> {
        let mut by_study: BTreeMap<&str, Vec<(usize, crate::backend::InstanceRef)>> =
            BTreeMap::new();
        for (index, item) in items.iter().enumerate() {
            by_study
                .entry(item.study_uid.as_str())
                .or_default()
                .push((index, item.clone()));
        }
        for (study_uid, group) in by_study {
            let backend = self.dicomweb_for_study(study_uid)?;
            let group_items: Vec<crate::backend::InstanceRef> =
                group.iter().map(|(_, item)| item.clone()).collect();
            let mut forward = |out: crate::backend::RetrieveOutcome| {
                let index = group[out.index].0;
                on_instance(crate::backend::RetrieveOutcome {
                    item: &items[index],
                    index,
                    object: out.object,
                });
            };
            match meter {
                Some(m) => {
                    backend.get_instance_objects_metered(&group_items, stop_tag, m, &mut forward)
                }
                None => backend.get_instance_objects(&group_items, stop_tag, &mut forward),
            }?;
        }
        Ok(())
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
        self.query_studies_cancellable(query, &QueryCancel::none(), &mut ())
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        observer: &mut dyn StudyQueryObserver,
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

        let mut pages = SearchPages::default();
        let searches: Vec<Vec<(String, String)>> = if query_terms.is_empty() {
            vec![common_params]
        } else {
            query_terms
                .into_iter()
                .map(|term| {
                    let mut params = common_params.clone();
                    params.push(term);
                    params
                })
                .collect()
        };

        for params in searches {
            cancel.check()?;
            let mut bundle = self.get_json("ImagingStudy", &params)?;
            let mut followed: HashSet<String> = HashSet::new();
            loop {
                let next = bundle_next_link(&bundle);
                let first_new = pages.studies.len();
                pages.absorb(&bundle);
                let new_studies = &pages.studies[first_new..];
                if !use_include {
                    self.fetch_subjects(new_studies, &mut pages.patients, cancel)?;
                }
                self.cache_studies(new_studies, &pages.endpoints);
                // Each page is shown as it lands (plan-45 §3.7).
                observer.partial(group_imaging_studies(new_studies, &pages.patients));

                // A server that pages must be followed, or everything past its
                // default page size is silently missing. Guard against a
                // `next` link that loops back and against runaway paging.
                let Some(url) = next else { break };
                if !followed.insert(url.clone()) {
                    warn!("FHIR query_studies: paging loops back to {url}; stopping");
                    break;
                }
                if followed.len() > FHIR_MAX_PAGES {
                    warn!("FHIR query_studies: more than {FHIR_MAX_PAGES} pages; stopping");
                    break;
                }
                cancel.check()?;
                bundle = self.get_json_url(&url)?;
            }
        }

        let patients = group_imaging_studies(&pages.studies, &pages.patients);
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
        let backend = self.dicomweb_for_study(study_instance_uid)?;
        backend.get_instance_object_raw(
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

    fn get_series_objects_with_total(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let backend = self.dicomweb_for_study(study_instance_uid)?;
        backend.get_series_objects_with_total(
            study_instance_uid,
            series_instance_uid,
            on_total,
            on_instance,
        )
    }

    fn get_instance_objects(
        &self,
        items: &[crate::backend::InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        on_instance: &mut dyn FnMut(crate::backend::RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.retrieve_by_study(items, stop_tag, None, on_instance)
    }

    fn get_instance_objects_metered(
        &self,
        items: &[crate::backend::InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        meter: &crate::backend::TransferMeter,
        on_instance: &mut dyn FnMut(crate::backend::RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.retrieve_by_study(items, stop_tag, Some(meter), on_instance)
    }

    /// Retrieval is the per-study DICOMweb backend's.
    fn stop_tag_bounds_transfer(&self) -> bool {
        true
    }

    fn retrieve_parallelism(&self) -> usize {
        // Mirrors the DICOMweb bound; the concrete per-study backend applies it.
        crate::backend::dicomweb::WADO_RETRIEVE_PARALLELISM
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

    // ── Paging (plan-45 §3.7) ────────────────────────────────────────────

    #[test]
    fn next_link_is_read_from_the_bundle() {
        let bundle = serde_json::json!({
            "resourceType": "Bundle",
            "link": [
                { "relation": "self", "url": "http://x/fhir/ImagingStudy" },
                { "relation": "next", "url": "http://x/fhir/page2" }
            ]
        });
        assert_eq!(
            bundle_next_link(&bundle).as_deref(),
            Some("http://x/fhir/page2")
        );
        assert_eq!(bundle_next_link(&serde_json::json!({ "link": [] })), None);
    }

    fn study_page(study_uid: &str, patient: &str, next: Option<String>) -> String {
        let mut links = vec![serde_json::json!({ "relation": "self", "url": "http://x" })];
        if let Some(url) = next {
            links.push(serde_json::json!({ "relation": "next", "url": url }));
        }
        serde_json::json!({
            "resourceType": "Bundle",
            "link": links,
            "entry": [
                { "resource": {
                    "resourceType": "ImagingStudy",
                    "id": study_uid,
                    "identifier": [{ "system": "urn:dicom:uid", "value": format!("urn:oid:{study_uid}") }],
                    "subject": { "reference": format!("Patient/{patient}") }
                }},
                { "resource": {
                    "resourceType": "Patient",
                    "id": patient,
                    "identifier": [{ "value": patient }],
                    "name": [{ "family": patient }]
                }}
            ]
        })
        .to_string()
    }

    /// Serve `metadata` (advertising `_include`) and answer every other GET
    /// with `route(base_url, path)`. Returns the base URL.
    fn serve_pages(route: impl Fn(&str, &str) -> String + Send + 'static) -> String {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}/fhir", server.server_addr());
        let base_for_pages = base.clone();
        std::thread::spawn(move || {
            let capability = serde_json::json!({
                "resourceType": "CapabilityStatement",
                "rest": [{ "resource": [{
                    "type": "ImagingStudy",
                    "searchInclude": ["ImagingStudy:subject"]
                }]}]
            })
            .to_string();
            while let Ok(Some(req)) = server.recv_timeout(std::time::Duration::from_secs(5)) {
                let path = req.url().split('?').next().unwrap_or("").to_owned();
                let body = if path.ends_with("/metadata") {
                    capability.clone()
                } else {
                    route(&base_for_pages, &path)
                };
                let _ = req.respond(tiny_http::Response::from_string(body));
            }
        });
        base
    }

    #[derive(Default)]
    struct Pages(Vec<usize>);

    impl StudyQueryObserver for Pages {
        fn partial(&mut self, patients: Vec<Patient>) {
            self.0.push(patients.iter().map(|p| p.studies.len()).sum());
        }
    }

    #[test]
    fn every_page_is_followed_and_shown_as_it_lands() {
        let base = serve_pages(|base, path| {
            if path.ends_with("/page2") {
                study_page("1.2.2", "p2", None)
            } else {
                study_page("1.2.1", "p1", Some(format!("{base}/page2")))
            }
        });
        let backend = FhirBackend::new(FhirConfig::new(&base));

        let mut pages = Pages::default();
        let patients = backend
            .query_studies_cancellable(&StudyQuery::default(), &QueryCancel::none(), &mut pages)
            .unwrap();

        let mut uids: Vec<String> = patients
            .iter()
            .flat_map(|p| p.studies.iter().map(|s| s.study_instance_uid.clone()))
            .collect();
        uids.sort();
        assert_eq!(uids, vec!["1.2.1", "1.2.2"], "page 2 must not be dropped");
        assert_eq!(pages.0, vec![1, 1], "one partial per page");
    }

    #[test]
    fn a_next_link_that_loops_back_stops_paging() {
        // Page 2 names itself as the next page.
        let base = serve_pages(|base, path| {
            if path.ends_with("/page2") {
                study_page("1.2.2", "p2", Some(format!("{base}/page2")))
            } else {
                study_page("1.2.1", "p1", Some(format!("{base}/page2")))
            }
        });
        let backend = FhirBackend::new(FhirConfig::new(&base));

        let patients = backend
            .query_studies_cancellable(&StudyQuery::default(), &QueryCancel::none(), &mut ())
            .unwrap();

        assert_eq!(patients.iter().map(|p| p.studies.len()).sum::<usize>(), 2);
    }
}
