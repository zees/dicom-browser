//! HTTP plumbing for the FHIR backend: client construction, JSON GET
//! helpers, and CapabilityStatement probing for `_include` support.

use crate::backend::dicomweb::http::SendTraced as _;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use log::{debug, error, info, warn};
use serde_json::Value;

use super::FhirBackend;
use crate::backend::BackendError;
use crate::backend::dicomweb::http::{
    HttpAuth, build_http_client, https_mismatch_hint, reqwest_error_chain,
};
use crate::config::FhirConfig;

impl FhirBackend {
    pub fn new(config: FhirConfig) -> Self {
        let auth = HttpAuth::from(&config);
        let client = build_http_client(Duration::from_secs(30), &auth);
        Self {
            base_url: config.address.trim_end_matches('/').to_owned(),
            auth,
            client,
            studies_cache: Mutex::new(HashMap::new()),
            endpoint_cache: Mutex::new(HashMap::new()),
            dicomweb_cache: Mutex::new(HashMap::new()),
            include_supported: Mutex::new(None),
        }
    }

    pub(super) fn endpoint(&self, suffix: &str) -> String {
        if suffix.is_empty() {
            self.base_url.clone()
        } else {
            format!("{}/{}", self.base_url, suffix.trim_start_matches('/'))
        }
    }

    /// Issue a GET against the FHIR base URL with the supplied suffix and
    /// query params, returning the parsed JSON body.
    ///
    /// Each request is bounded by the HTTP client's own request timeout — not by
    /// the UI's query check-in interval, which only governs when the user is
    /// *asked* whether to keep waiting.
    pub(super) fn get_json(
        &self,
        suffix: &str,
        params: &[(String, String)],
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
        let result = self.get_json_at(&url, &request_url);
        // A search (it has parameters) is a query; a read of the
        // CapabilityStatement or of one resource is not (plan-70 §4).
        if !params.is_empty() {
            crate::audit::query(
                crate::audit::Peer::http(&self.base_url),
                crate::audit::QueryRecord::Http {
                    url: request_url.to_string(),
                },
                result.is_ok(),
            );
        }
        result
    }

    /// The request behind [`Self::get_json`]; `url` is the endpoint without
    /// the query string, for messages.
    fn get_json_at(&self, url: &str, request_url: &reqwest::Url) -> Result<Value, BackendError> {
        let request = self
            .client
            .get(request_url.clone())
            .header("Accept", "application/fhir+json");
        let resp = request.send_traced("FHIR GET").map_err(|e| {
            error!("FHIR request failed for {request_url}: {e}");
            BackendError(format!(
                "FHIR request failed for {url}: {e}{}",
                https_mismatch_hint(url, &e)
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
    pub(super) fn get_json_url(&self, url: &str) -> Result<Value, BackendError> {
        debug!("FHIR GET {url}");
        let request = self
            .client
            .get(url)
            .header("Accept", "application/fhir+json");
        let resp = request.send_traced("FHIR GET").map_err(|e| {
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

    pub(super) fn supports_include(&self) -> bool {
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
}

/// Test reachability of a FHIR endpoint by fetching its CapabilityStatement.
pub fn echo(config: &FhirConfig) -> Result<String, String> {
    let base = config.address.trim_end_matches('/');
    let client = build_http_client(Duration::from_secs(10), &HttpAuth::from(config));
    let url = format!("{base}/metadata");
    match client
        .get(&url)
        .header("Accept", "application/fhir+json")
        .send_traced("FHIR metadata")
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
