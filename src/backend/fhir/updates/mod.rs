//! FHIR "get updates" backend: the webhook-listener thread, blocking Patient
//! fetch, and the FHIR-JSON parsing helpers.
//!
//! `app::fhir_state::FhirState` owns the lifecycle (bind a port, spawn
//! [`run_webhook_server`], hold the results) but the networking and JSON
//! parsing live here so the UI stays rendering-only. Egui-free.

mod json;
mod server;
mod subscriptions;

pub use json::{format_human_name, imaging_study_uid, series_modality};
pub use server::run_webhook_server;
pub use subscriptions::{
    create_subscription, delete_subscription, fetch_patient_blocking, get_fhir_json,
    list_subscriptions, reactivate_subscription,
};

use serde_json::Value;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
