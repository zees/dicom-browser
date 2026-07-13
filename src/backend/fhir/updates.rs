//! FHIR "get updates" backend: the webhook-listener thread, blocking Patient
//! fetch, and the FHIR-JSON parsing helpers.
//!
//! `app::fhir_state::FhirState` owns the lifecycle (bind a port, spawn
//! [`run_webhook_server`], hold the results) but the networking and JSON
//! parsing live here so the UI stays rendering-only. Egui-free.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use log::{debug, error, info};
use serde_json::Value;

use crate::backend::dicomweb::http::{build_http_client, https_mismatch_hint, reqwest_error_chain};

/// One change notification delivered to the webhook, flattened for display.
pub struct UpdateEntry {
    pub timestamp: String,
    pub resource_type: String,
    pub resource_id: String,
    pub method: String,
    pub summary: String,
    /// Full FHIR resource as delivered in the notification Bundle. Drives the
    /// details panel (series listing, study identifiers, patient demographics)
    /// without re-querying the server.
    pub resource: Option<Value>,
    /// Resolved `Patient/{id}` reference if the resource carries one
    /// (ImagingStudy.subject, or Patient.id self-reference).
    pub patient_ref: Option<String>,
}

/// State of an on-demand Patient fetch for the details panel.
#[derive(Clone)]
pub enum PatientFetchState {
    Loading,
    Loaded(Value),
    Failed(String),
}

/// A `Subscription` resource as summarized from a server list query. Drives the
/// management dialog's table and the notifications tree's top level.
#[derive(Clone)]
pub struct SubscriptionInfo {
    /// Full resource URL for GET (status) / DELETE.
    pub url: String,
    /// `criteria` string, e.g. `ImagingStudy?` or `Patient?_id=P001`.
    pub criteria: String,
    /// Current `status`: requested / active / error / off.
    pub status: String,
    /// `channel.endpoint` the server delivers to.
    pub endpoint: String,
    /// `error` field if the server recorded a delivery failure.
    pub error: Option<String>,
}

impl SubscriptionInfo {
    /// The resource type named by the criteria (`ImagingStudy?...` →
    /// `ImagingStudy`). Empty when the criteria is malformed.
    pub fn resource_type(&self) -> &str {
        self.criteria.split(['?', '/']).next().unwrap_or("").trim()
    }

    /// Our locally-generated subscription id, recovered from the endpoint path
    /// (`.../webhook/fhir/{client_id}/{local_id}`). Used to correlate the
    /// server-side record with locally-received notifications.
    pub fn local_id(&self) -> Option<String> {
        webhook_local_id(&self.endpoint)
    }

    /// Whether this subscription's endpoint routes to *this* client, i.e. its
    /// path carries our `client_id` segment.
    pub fn is_ours(&self, client_id: &str) -> bool {
        !client_id.is_empty() && self.endpoint.contains(&format!("/{client_id}/"))
    }
}

/// Extract the trailing local-subscription id from a webhook endpoint or an
/// incoming request path. Both take the form `.../webhook/fhir/{client}/{local}`
/// (possibly with a query string), so the local id is the last non-empty path
/// segment. Returns `None` for the legacy path `.../webhook/fhir`.
pub fn webhook_local_id(path_or_url: &str) -> Option<String> {
    let path = path_or_url.split('?').next().unwrap_or(path_or_url);
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    if last.is_empty() || last == "fhir" {
        None
    } else {
        Some(last.to_owned())
    }
}

// ---------------------------------------------------------------------------
// Webhook listener thread
// ---------------------------------------------------------------------------

/// Run the webhook listener loop until `shutdown` is set, forwarding each parsed
/// notification entry on `tx`. Intended to run on its own thread.
pub fn run_webhook_server(
    server: tiny_http::Server,
    port: u16,
    tx: mpsc::Sender<(String, UpdateEntry)>,
    shutdown: Arc<AtomicBool>,
) {
    info!("FHIR webhook listener started on port {port}");

    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match server.recv_timeout(Duration::from_millis(250)) {
            Ok(Some(mut req)) => {
                // Route by the trailing path segment so notifications land under
                // the subscription that produced them. Empty for the legacy path.
                let local_sub_id = webhook_local_id(req.url()).unwrap_or_default();
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let now = chrono::Local::now().format("%H:%M:%S").to_string();

                if let Ok(bundle) = serde_json::from_str::<Value>(&body) {
                    let entries = bundle
                        .get("entry")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for entry in &entries {
                        let resource = entry.get("resource");
                        let resource_type = resource
                            .and_then(|r| r.get("resourceType"))
                            .and_then(Value::as_str)
                            .unwrap_or("Unknown")
                            .to_owned();
                        let resource_id = resource
                            .and_then(|r| r.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let method = entry
                            .get("request")
                            .and_then(|r| r.get("method"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let summary = make_summary(resource, &resource_type);
                        let patient_ref = extract_patient_ref(resource, &resource_type);
                        let _ = tx.send((
                            local_sub_id.clone(),
                            UpdateEntry {
                                timestamp: now.clone(),
                                resource_type,
                                resource_id,
                                method,
                                summary,
                                resource: resource.cloned(),
                                patient_ref,
                            },
                        ));
                    }
                }

                let _ = req.respond(tiny_http::Response::from_string("").with_status_code(200));
            }
            Ok(None) => {}
            Err(e) => {
                error!("Webhook listener error: {e}");
                break;
            }
        }
    }

    info!("FHIR webhook listener stopped");
}

/// Normalize the patient reference for an incoming notification to the form
/// `Patient/{id}` so the details cache can be keyed consistently regardless of
/// whether the server delivered a relative reference, an absolute URL, or a
/// Patient resource itself.
fn extract_patient_ref(resource: Option<&Value>, resource_type: &str) -> Option<String> {
    let resource = resource?;
    match resource_type {
        "Patient" => {
            let id = resource.get("id").and_then(Value::as_str)?;
            Some(format!("Patient/{id}"))
        }
        "ImagingStudy" => {
            let raw = resource
                .get("subject")
                .and_then(|s| s.get("reference"))
                .and_then(Value::as_str)?;
            // Strip any absolute URL prefix so cache keys collapse across
            // `Patient/X` and `https://srv/fhir/Patient/X` representations.
            let trimmed = raw.trim();
            if let Some(idx) = trimmed.rfind("Patient/") {
                Some(trimmed[idx..].to_owned())
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => None,
    }
}

/// Blocking GET of a Patient resource (or absolute reference URL).
pub fn fetch_patient_blocking(
    base: &str,
    token: Option<&str>,
    reference: &str,
) -> PatientFetchState {
    let url = if reference.starts_with("http://") || reference.starts_with("https://") {
        reference.to_owned()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            reference.trim_start_matches('/')
        )
    };

    let client = build_http_client(Duration::from_secs(10), token);
    let resp = match client
        .get(&url)
        .header("Accept", "application/fhir+json")
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            let hint = https_mismatch_hint(&url, &e);
            return PatientFetchState::Failed(format!("{}{}", reqwest_error_chain(&e), hint));
        }
    };

    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().unwrap_or_default();
        return PatientFetchState::Failed(format!("HTTP {code} — {body}"));
    }

    match resp.json::<Value>() {
        Ok(v) => PatientFetchState::Loaded(v),
        Err(e) => PatientFetchState::Failed(format!("invalid JSON ({e})")),
    }
}

/// Create a rest-hook `Subscription` on the FHIR server. Returns the resolved
/// `Location` URL of the created resource on success, or an error message.
pub fn create_subscription(
    base: &str,
    token: Option<&str>,
    criteria: &str,
    webhook_url: &str,
) -> Result<String, String> {
    let base = base.trim_end_matches('/');
    let body = serde_json::json!({
        "resourceType": "Subscription",
        "status": "requested",
        "reason": "Notify on resource changes",
        "criteria": criteria,
        "channel": {
            "type": "rest-hook",
            "endpoint": webhook_url,
            "payload": "application/fhir+json"
        }
    });

    let client = build_http_client(Duration::from_secs(15), token);
    let post_url = format!("{base}/Subscription");
    match client
        .post(&post_url)
        .header("Content-Type", "application/fhir+json")
        .json(&body)
        .send()
    {
        Ok(resp) if resp.status().is_success() => {
            let location = resp
                .headers()
                .get("Location")
                .and_then(|v| v.to_str().ok())
                .map(|s| {
                    if s.starts_with("http") {
                        s.to_owned()
                    } else {
                        format!("{base}/{}", s.trim_start_matches('/'))
                    }
                })
                .unwrap_or_else(|| format!("{base}/Subscription/unknown"));
            Ok(location)
        }
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().unwrap_or_default();
            Err(format!("HTTP {status} — {text}"))
        }
        Err(e) => {
            let hint = https_mismatch_hint(&post_url, &e);
            Err(format!("{}{}", reqwest_error_chain(&e), hint))
        }
    }
}

/// DELETE a subscription resource by its full URL.
pub fn delete_subscription(url: &str, token: Option<&str>) -> Result<(), String> {
    let client = build_http_client(Duration::from_secs(10), token);
    client
        .delete(url)
        .send()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Reactivate a subscription that the server marked `error`/`off`: GET the
/// resource, set its `status` back to `requested`, and PUT it. The server
/// re-runs activation and resumes delivery. Best-effort — errors are returned
/// for logging, not shown to the user.
pub fn reactivate_subscription(url: &str, token: Option<&str>) -> Result<(), String> {
    let mut body = get_fhir_json(url, token)?;
    match body.as_object_mut() {
        Some(obj) => {
            obj.insert("status".to_owned(), Value::String("requested".to_owned()));
        }
        None => return Err("subscription resource was not a JSON object".to_owned()),
    }

    let client = build_http_client(Duration::from_secs(15), token);
    match client
        .put(url)
        .header("Content-Type", "application/fhir+json")
        .json(&body)
        .send()
    {
        Ok(resp) if resp.status().is_success() => Ok(()),
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().unwrap_or_default();
            Err(format!("HTTP {status} — {text}"))
        }
        Err(e) => Err(reqwest_error_chain(&e)),
    }
}

/// GET all `Subscription` resources from the server and summarize them for the
/// management table. Returns every subscription the server exposes; the caller
/// filters to "ours" via [`SubscriptionInfo::is_ours`] unless "Show all" is set.
pub fn list_subscriptions(
    base: &str,
    token: Option<&str>,
) -> Result<Vec<SubscriptionInfo>, String> {
    let base = base.trim_end_matches('/');
    // Ask for a generous page; most servers cap this but it avoids paging for
    // the common case of a handful of subscriptions.
    let url = format!("{base}/Subscription?_count=200");
    debug!("FHIR GET {url}");
    let bundle = get_fhir_json(&url, token)?;
    let entry_count = bundle
        .get("entry")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let bundle_total = bundle.get("total").and_then(Value::as_u64);
    let parsed = parse_subscription_bundle(&bundle, base);
    // A gap between Bundle entries and parsed Subscriptions means entries were
    // present but not recognized as R4 `Subscription` resources (e.g. an R5
    // shape, or OperationOutcome entries) — the usual HAPI-vs-gateway divergence.
    debug!(
        "FHIR Subscription list: bundle.total={bundle_total:?} entries={entry_count} parsed={}",
        parsed.len()
    );
    Ok(parsed)
}

/// Parse a `Bundle` of `Subscription` resources into display summaries. Pure —
/// split out from [`list_subscriptions`] so the parsing is unit-testable.
fn parse_subscription_bundle(bundle: &Value, base: &str) -> Vec<SubscriptionInfo> {
    let entries = bundle.get("entry").and_then(Value::as_array);
    let Some(entries) = entries else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for entry in entries {
        let Some(res) = entry.get("resource") else {
            continue;
        };
        if res.get("resourceType").and_then(Value::as_str) != Some("Subscription") {
            continue;
        }
        let id = res.get("id").and_then(Value::as_str).unwrap_or("");
        // Prefer the entry's fullUrl for GET/DELETE; fall back to base + id.
        let url = entry
            .get("fullUrl")
            .and_then(Value::as_str)
            .filter(|s| s.starts_with("http"))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{base}/Subscription/{id}"));
        // R4 uses top-level `criteria`; R5 moves the filter under
        // `criteria`/`filterBy`, but the R4 field is what this app creates.
        let criteria = res
            .get("criteria")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let status = res
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let endpoint = res
            .pointer("/channel/endpoint")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let error = res
            .get("error")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        out.push(SubscriptionInfo {
            url,
            criteria,
            status,
            endpoint,
            error,
        });
    }
    out
}

/// GET a FHIR resource as JSON, returning a formatted error string on any
/// transport/HTTP/parse failure. Used for status refresh and capability checks.
pub fn get_fhir_json(url: &str, token: Option<&str>) -> Result<Value, String> {
    let client = build_http_client(Duration::from_secs(10), token);
    let resp = match client.get(url).send() {
        Ok(r) => r,
        Err(e) => {
            let hint = https_mismatch_hint(url, &e);
            return Err(format!("{}{}", reqwest_error_chain(&e), hint));
        }
    };
    if !resp.status().is_success() {
        let code = resp.status();
        let text = resp.text().unwrap_or_default();
        return Err(format!("HTTP {code} — {text}"));
    }
    resp.json::<Value>()
        .map_err(|e| format!("invalid JSON ({e})"))
}

// ---------------------------------------------------------------------------
// FHIR-JSON parsing helpers (used by the dialog's detail rendering)
// ---------------------------------------------------------------------------

pub fn format_human_name(name: &Value) -> String {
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
        format!("{family}, {given}")
    }
}

pub fn imaging_study_uid(study: &Value) -> Option<String> {
    let identifiers = study.get("identifier").and_then(Value::as_array)?;
    for ident in identifiers {
        let system = ident.get("system").and_then(Value::as_str).unwrap_or("");
        if system.eq_ignore_ascii_case("urn:dicom:uid") {
            let value = ident.get("value").and_then(Value::as_str)?;
            return Some(strip_uid_prefix(value));
        }
    }
    identifiers
        .first()
        .and_then(|i| i.get("value").and_then(Value::as_str))
        .map(strip_uid_prefix)
}

fn strip_uid_prefix(s: &str) -> String {
    s.strip_prefix("urn:oid:")
        .or_else(|| s.strip_prefix("urn:dicom:uid:"))
        .unwrap_or(s)
        .to_owned()
}

pub fn series_modality(series: &Value) -> String {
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

fn make_summary(resource: Option<&Value>, resource_type: &str) -> String {
    match resource_type {
        "Patient" => {
            let name = resource
                .and_then(|r| r.get("name"))
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|n| n.get("text").or_else(|| n.get("family")))
                .and_then(Value::as_str)
                .unwrap_or("");
            let id = resource
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            format!("{name} ({id})")
                .trim_matches(|c| c == '(' || c == ')' || c == ' ')
                .to_owned()
        }
        "ImagingStudy" => {
            let desc = resource
                .and_then(|r| r.get("description"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let date = resource
                .and_then(|r| r.get("started"))
                .and_then(Value::as_str)
                .and_then(|s| s.get(..10))
                .unwrap_or("");
            format!("{desc} {date}").trim().to_owned()
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn webhook_local_id_extracts_trailing_segment() {
        assert_eq!(
            webhook_local_id("/webhook/fhir/CID/LID").as_deref(),
            Some("LID")
        );
        // Query string is ignored.
        assert_eq!(
            webhook_local_id("/webhook/fhir/CID/LID?foo=bar").as_deref(),
            Some("LID")
        );
        // Absolute URL form.
        assert_eq!(
            webhook_local_id("http://host:9090/webhook/fhir/CID/LID").as_deref(),
            Some("LID")
        );
        // Legacy path with no local id → None (routes to the default bucket).
        assert_eq!(webhook_local_id("/webhook/fhir"), None);
        assert_eq!(webhook_local_id("/webhook/fhir/"), None);
    }

    #[test]
    fn is_ours_matches_client_id_segment() {
        let sub = |endpoint: &str| SubscriptionInfo {
            url: String::new(),
            criteria: "ImagingStudy?".to_owned(),
            status: "active".to_owned(),
            endpoint: endpoint.to_owned(),
            error: None,
        };
        let mine = sub("http://host:9090/webhook/fhir/CID/LID");
        assert!(mine.is_ours("CID"));
        assert_eq!(mine.local_id().as_deref(), Some("LID"));
        // A different client's endpoint is not ours.
        assert!(!mine.is_ours("OTHER"));
        // An empty client id never matches (avoids matching everything).
        assert!(!mine.is_ours(""));
        // Endpoint without our segment.
        assert!(!sub("http://host/webhook/fhir/OTHER/X").is_ours("CID"));
    }

    #[test]
    fn resource_type_from_criteria() {
        let rt = |c: &str| {
            SubscriptionInfo {
                url: String::new(),
                criteria: c.to_owned(),
                status: String::new(),
                endpoint: String::new(),
                error: None,
            }
            .resource_type()
            .to_owned()
        };
        assert_eq!(rt("ImagingStudy?"), "ImagingStudy");
        assert_eq!(rt("Patient?_id=P001"), "Patient");
        assert_eq!(rt("Patient/123"), "Patient");
        assert_eq!(rt(""), "");
    }

    #[test]
    fn parse_bundle_extracts_subscriptions_and_skips_others() {
        let bundle = json!({
            "resourceType": "Bundle",
            "entry": [
                {
                    "fullUrl": "http://srv/fhir/Subscription/1",
                    "resource": {
                        "resourceType": "Subscription",
                        "id": "1",
                        "status": "active",
                        "criteria": "ImagingStudy?",
                        "channel": { "endpoint": "http://host:9090/webhook/fhir/CID/LID" }
                    }
                },
                {
                    // Non-Subscription entry (e.g. an OperationOutcome) is skipped.
                    "resource": { "resourceType": "OperationOutcome" }
                },
                {
                    // No fullUrl → url falls back to base + id.
                    "resource": {
                        "resourceType": "Subscription",
                        "id": "2",
                        "status": "error",
                        "error": "endpoint unreachable",
                        "criteria": "Patient?",
                        "channel": { "endpoint": "http://elsewhere/hook" }
                    }
                }
            ]
        });
        let subs = parse_subscription_bundle(&bundle, "http://srv/fhir");
        assert_eq!(subs.len(), 2);

        assert_eq!(subs[0].url, "http://srv/fhir/Subscription/1");
        assert_eq!(subs[0].status, "active");
        assert!(subs[0].is_ours("CID"));
        assert_eq!(subs[0].error, None);

        assert_eq!(subs[1].url, "http://srv/fhir/Subscription/2");
        assert_eq!(subs[1].status, "error");
        assert_eq!(subs[1].error.as_deref(), Some("endpoint unreachable"));
        assert!(!subs[1].is_ours("CID"));
    }

    #[test]
    fn parse_bundle_empty_when_no_entries() {
        assert!(
            parse_subscription_bundle(&json!({"resourceType": "Bundle"}), "http://b").is_empty()
        );
    }
}
