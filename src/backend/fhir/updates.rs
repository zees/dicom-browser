//! FHIR "get updates" backend: the webhook-listener thread, blocking Patient
//! fetch, and the FHIR-JSON parsing helpers.
//!
//! The dialog in `ui::get_updates_dialog` owns the lifecycle (bind a port, spawn
//! [`run_webhook_server`], render the results) but the networking and JSON
//! parsing live here so `ui` stays rendering-only. Egui-free.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use log::{error, info};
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

// ---------------------------------------------------------------------------
// Webhook listener thread
// ---------------------------------------------------------------------------

/// Run the webhook listener loop until `shutdown` is set, forwarding each parsed
/// notification entry on `tx`. Intended to run on its own thread.
pub fn run_webhook_server(
    server: tiny_http::Server,
    port: u16,
    tx: mpsc::Sender<UpdateEntry>,
    shutdown: Arc<AtomicBool>,
) {
    info!("FHIR webhook listener started on port {port}");

    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match server.recv_timeout(Duration::from_millis(250)) {
            Ok(Some(mut req)) => {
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
                        let _ = tx.send(UpdateEntry {
                            timestamp: now.clone(),
                            resource_type,
                            resource_id,
                            method,
                            summary,
                            resource: resource.cloned(),
                            patient_ref,
                        });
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
