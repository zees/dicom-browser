use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use log::{error, info};
use serde_json::Value;

use super::{UpdateEntry, webhook_local_id};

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
