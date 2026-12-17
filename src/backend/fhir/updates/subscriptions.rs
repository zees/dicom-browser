use crate::backend::dicomweb::http::SendTraced as _;
use std::time::Duration;

use log::debug;
use serde_json::Value;

use super::{PatientFetchState, SubscriptionInfo};
use crate::backend::dicomweb::http::{
    HttpAuth, build_http_client, https_mismatch_hint, reqwest_error_chain,
};

/// Blocking GET of a Patient resource (or absolute reference URL).
pub fn fetch_patient_blocking(base: &str, auth: &HttpAuth, reference: &str) -> PatientFetchState {
    let url = if reference.starts_with("http://") || reference.starts_with("https://") {
        reference.to_owned()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            reference.trim_start_matches('/')
        )
    };

    let client = build_http_client(Duration::from_secs(10), auth);
    let resp = match client
        .get(&url)
        .header("Accept", "application/fhir+json")
        .send_traced("FHIR GET")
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
    auth: &HttpAuth,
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

    let client = build_http_client(Duration::from_secs(15), auth);
    let post_url = format!("{base}/Subscription");
    match client
        .post(&post_url)
        .header("Content-Type", "application/fhir+json")
        .json(&body)
        .send_traced("FHIR Subscription create")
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
pub fn delete_subscription(url: &str, auth: &HttpAuth) -> Result<(), String> {
    let client = build_http_client(Duration::from_secs(10), auth);
    client
        .delete(url)
        .send_traced("FHIR Subscription delete")
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Reactivate a subscription that the server marked `error`/`off`: GET the
/// resource, set its `status` back to `requested`, and PUT it. The server
/// re-runs activation and resumes delivery. Best-effort — errors are returned
/// for logging, not shown to the user.
pub fn reactivate_subscription(url: &str, auth: &HttpAuth) -> Result<(), String> {
    let mut body = get_fhir_json(url, auth)?;
    match body.as_object_mut() {
        Some(obj) => {
            obj.insert("status".to_owned(), Value::String("requested".to_owned()));
        }
        None => return Err("subscription resource was not a JSON object".to_owned()),
    }

    let client = build_http_client(Duration::from_secs(15), auth);
    match client
        .put(url)
        .header("Content-Type", "application/fhir+json")
        .json(&body)
        .send_traced("FHIR Subscription update")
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
pub fn list_subscriptions(base: &str, auth: &HttpAuth) -> Result<Vec<SubscriptionInfo>, String> {
    let base = base.trim_end_matches('/');
    // Ask for a generous page; most servers cap this but it avoids paging for
    // the common case of a handful of subscriptions.
    let url = format!("{base}/Subscription?_count=200");
    debug!("FHIR GET {url}");
    let bundle = get_fhir_json(&url, auth)?;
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
pub fn get_fhir_json(url: &str, auth: &HttpAuth) -> Result<Value, String> {
    let client = build_http_client(Duration::from_secs(10), auth);
    let resp = match client.get(url).send_traced("FHIR GET") {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
