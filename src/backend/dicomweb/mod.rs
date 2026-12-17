//! DICOMweb backend using QIDO-RS for queries and WADO-RS for retrieval.

mod changes;
mod delete;
pub(crate) mod http;
mod json;
mod json_instance;
mod qido;
mod raw_query;
mod send_rs;
mod store_gate;
mod stow;
mod wado;

use crate::backend::dicomweb::http::SendTraced as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use dicom_object::{DefaultDicomObject, InMemDicomObject, OpenFileOptions, file::ReadPreamble};
use log::{debug, error, info, warn};
use reqwest::blocking::Client;
use serde::Deserialize;

use super::{
    BackendError, DicomBackend, Instance, InstanceRef, LoadState, Patient, QueryCancel,
    RetrieveOutcome, SendRsCapable, Series, StudyQuery, StudyQueryObserver, TRANSFER_ABORTED,
    TransferMeter, is_image_modality, is_rtdose, is_rtplan, is_rtstruct,
};
use crate::config::{DicomWebConfig, InstanceEncoding, RtMetadataQuery};
use changes::{FeedLevel, feed_state};
use http::{HttpAuth, build_http_client, https_mismatch_hint, reqwest_error_chain};
use json::{collect_attributes, get_tag_str};
use store_gate::StoreGate;
use stow::StowPayload;
pub(crate) use wado::WADO_RETRIEVE_PARALLELISM;
use wado::is_encoding_refusal;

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
    /// Whether the RT sweep may read RT metadata by query (plan-57).
    rt_metadata_query: RtMetadataQuery,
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
            rt_metadata_query: config.rt_metadata_query,
        }
    }

    fn endpoint(&self, suffix: &str) -> String {
        if suffix.is_empty() {
            self.base_url.clone()
        } else {
            format!("{}/{}", self.base_url, suffix.trim_start_matches('/'))
        }
    }

    /// Bounded parallel WADO-RS retrieve behind both batch entry points;
    /// `meter`, when given, is fed every body as it arrives.
    fn retrieve_batch(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        meter: Option<&TransferMeter>,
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
                // Counts as finished when it drops, at the end of this call.
                let transfer = meter.map(TransferMeter::start);
                // Bulk fetches of one instance run sequentially in here: the
                // batch engine already bounds the fan-out, and nesting another
                // pool would multiply it.
                let result = self.fetch_instance_object(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    stop_tag,
                    transfer.as_ref(),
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
                    // Stopped on purpose by the caller's meter (background
                    // work yielding to the user): not a failure worth an error.
                    Err(e) if e.0.contains(TRANSFER_ABORTED) => {
                        failed += 1;
                        info!(
                            "WADO-RS instance {} transfer aborted by the caller",
                            out.item.sop_uid
                        );
                    }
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
        .send_traced("echo OPTIONS")
    {
        let status = resp.status().as_u16();
        if status < 500 {
            return Ok(format!("OPTIONS -> HTTP {status}"));
        }
    }

    // 2. Try a known health path.
    let health_url = format!("{base}/health");
    if let Ok(resp) = client.get(&health_url).send_traced("echo health")
        && resp.status().is_success()
    {
        return Ok(format!("GET /health -> HTTP {}", resp.status().as_u16()));
    }

    // 3. Fall back to HEAD on the base URL.
    match client.head(base).send_traced("echo HEAD") {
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
        .send_traced("capabilities")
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

/// The IMAGE-level QIDO-RS parameters `query_instances` sends: the modality's
/// optional return keys.
fn instance_query_params(modality: &str) -> Vec<(String, String)> {
    let mut fields: Vec<&str> = Vec::new();
    if is_rtstruct(modality) {
        fields.extend([
            "30060002", // StructureSetLabel
            "30060004", // StructureSetName
            "30060008", // StructureSetDate
            "30060009", // StructureSetTime
        ]);
    }
    if is_rtplan(modality) {
        fields.extend([
            "300A0002", // RTPlanLabel
            "300A0003", // RTPlanName
            "300A0004", // RTPlanDescription
            "300A0006", // RTPlanDate
            "300A0007", // RTPlanTime
            "300A000A", // PlanIntent
            "30100077", // TreatmentSite
        ]);
    }
    if is_rtdose(modality) {
        fields.extend([
            "00080023", // ContentDate
            "00080033", // ContentTime
            "30040004", // DoseType
            "30040006", // DoseComment
            "3004000A", // DoseSummationType
        ]);
    }
    if is_image_modality(modality) {
        fields.extend([
            "00200032", // ImagePositionPatient
            "00280010", // Rows
            "00280011", // Columns
        ]);
    }
    fields
        .into_iter()
        .map(|f| ("includefield".to_owned(), f.to_owned()))
        .collect()
}

fn instance_from_dataset(ds: &serde_json::Value) -> Instance {
    Instance {
        sop_instance_uid: get_tag_str(ds, "00080018"),
        sop_class_uid: get_tag_str(ds, "00080016"),
        instance_number: get_tag_str(ds, "00200013"),
        attributes: collect_attributes(ds),
    }
}

impl DicomBackend for DicomwebBackend {
    fn name(&self) -> &str {
        &self.base_url
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_impl(query, &QueryCancel::none(), &mut ())
    }

    fn raw_find(
        &self,
        req: &super::RawFindRequest,
        cancel: &QueryCancel,
        on_event: &mut dyn FnMut(super::FindEvent),
    ) -> Result<(), BackendError> {
        self.raw_find_impl(req, cancel, on_event)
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
        let params = instance_query_params(modality);
        let datasets = self.send_json_query(&suffix, &params)?;
        info!(
            "QIDO-RS query_instances: {} instances found for series={series_instance_uid}",
            datasets.len()
        );
        Ok(datasets.iter().map(instance_from_dataset).collect())
    }

    fn query_instances_with_keys(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
        keys: &InMemDicomObject,
    ) -> Result<Option<Vec<(Instance, InMemDicomObject)>>, BackendError> {
        if self.rt_metadata_query == RtMetadataQuery::Off {
            return Ok(None);
        }
        let suffix = format!("studies/{study_instance_uid}/series/{series_instance_uid}/instances");
        // The template repeats some of the plain query's keys (a plan's label
        // and dates); each is asked for once, as the DIMSE identifier merge
        // does by tag.
        let mut params = instance_query_params(modality);
        for path in qido::includefield_paths(keys) {
            let param = ("includefield".to_owned(), path);
            if !params.contains(&param) {
                params.push(param);
            }
        }
        let datasets = self.send_json_query(&suffix, &params)?;
        debug!(
            "QIDO-RS query_instances_with_keys: {} instance(s) for series={series_instance_uid}",
            datasets.len()
        );
        let mut answers = Vec::with_capacity(datasets.len());
        for ds in datasets {
            let instance = instance_from_dataset(&ds);
            // An answer that does not parse leaves its instance out: the
            // caller retrieves it instead, as for any instance not answered.
            match json_instance::query_answer_object(ds) {
                Ok(obj) => answers.push((instance, obj)),
                Err(e) => warn!(
                    "QIDO-RS query answer for {} unusable: {e}",
                    instance.sop_instance_uid
                ),
            }
        }
        Ok(Some(answers))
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
            None,
        )
    }

    fn get_instance_object_raw(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        _sop_class_uid: &str,
    ) -> Result<
        (
            DefaultDicomObject,
            Option<crate::dicomhelper::raw_bytes::RawInstance>,
        ),
        BackendError,
    > {
        debug!("WADO-RS get_instance (with bytes): sop={sop_instance_uid}");
        self.fetch_instance_object_raw(study_instance_uid, series_instance_uid, sop_instance_uid)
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
            None,
        )
    }

    /// Bounded HTTP fan-out. This used to spawn one thread per instance with no
    /// ceiling at all — a 500-slice series meant 500 live threads and 500
    /// simultaneous requests at the server. The shared batch engine caps it
    /// (plan-32 §3.3).
    fn retrieve_parallelism(&self) -> usize {
        WADO_RETRIEVE_PARALLELISM
    }

    /// Part-10 is parsed off the socket and the response dropped at the stop
    /// tag (`fetch_instance_until`); DICOM JSON never requests bulk data past
    /// it.
    fn stop_tag_bounds_transfer(&self) -> bool {
        true
    }

    fn get_instance_objects(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.retrieve_batch(items, stop_tag, None, on_instance)
    }

    fn get_instance_objects_metered(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<dicom_core::Tag>,
        meter: &TransferMeter,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.retrieve_batch(items, stop_tag, Some(meter), on_instance)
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

#[cfg(test)]
pub(super) mod tests {
    use super::DicomwebBackend;
    use crate::config::DicomWebConfig;
    use dicom_dictionary_std::tags;

    /// A backend pointed at an address nothing is listening on, so any HTTP
    /// request the probe made would be obvious: it would have to time out.
    pub(in crate::backend::dicomweb) fn unreachable_backend() -> DicomwebBackend {
        // TEST-NET-1 (RFC 5737), never routable.
        DicomwebBackend::new(DicomWebConfig::new("http://192.0.2.1:1/dicom-web"))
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
                tags::PIXEL_DATA,
            )
            .unwrap();
        assert!(header.get(tags::PIXEL_DATA).is_none());
    }
}
