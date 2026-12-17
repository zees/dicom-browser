//! The OTLP audit transport (plan-70 decision 11): queued messages as OTLP
//! log records, POSTed to a collector's `/v1/logs`.
//!
//! The request is built here rather than through the SDK's log exporter, so
//! the sender sees what the collector answered: a batch is acknowledged only
//! on a 2xx that rejects no record, and stays queued otherwise.
//!
//! One record per message. Its body is the A.5 XML, exactly what syslog would
//! carry. The syslog header fields go along as attributes, under the names
//! the collector's syslog receiver writes and its syslog exporter reads
//! (`appname`, `hostname`, `proc_id`, `msg_id`, `priority`, `version`), so a
//! collector can frame the message toward an ARR without parsing the XML.

use chrono::{DateTime, Utc};
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message as _;
use reqwest::blocking::Client;

use super::queue::QueuedMessage;
use super::syslog;
use crate::backend::dicomweb::http::reqwest_error_chain;
use crate::config::AtnaSettings;
use crate::logging::otlp::{http_client, otlp_endpoint_policy, resource_attributes, signal_url};

/// The instrumentation scope of every audit record.
pub(super) const SCOPE: &str = "dicom_browser.audit";
/// `LogRecord.event_name` of every audit record.
pub(super) const EVENT_NAME: &str = "dicom.audit";

/// What every record says besides its own queue row.
pub(super) struct Context {
    /// AuditSourceIdentification/@AuditSourceID, as the XML has it.
    pub source_id: String,
    pub header: syslog::Header,
}

/// The configured collector, ready to POST to.
pub(super) struct Exporter {
    client: Client,
    url: String,
}

impl Exporter {
    /// Check `settings` and build the client; nothing is sent yet. Audit
    /// messages name patients, so the endpoint must be `https://` and a
    /// client identity is required (plan-70 §3). `allow_loopback_http` lets
    /// the tests use a plain-http collector on this machine.
    pub(super) fn new(settings: &AtnaSettings, allow_loopback_http: bool) -> Result<Self, String> {
        let endpoint = settings
            .otlp_endpoint()
            .ok_or("no OTLP collector endpoint is configured")?;
        let base = otlp_endpoint_policy(endpoint, allow_loopback_http)?;
        let cert = settings.client_cert().ok_or(
            "no client certificate: the collector link must be mutually authenticated (ITI-19)",
        )?;
        let client = http_client(Some(cert), settings.client_key())?;
        Ok(Self {
            client,
            url: signal_url(&base, "logs"),
        })
    }

    pub(super) fn describe(&self) -> String {
        format!("OTLP/HTTP to {}", self.url)
    }

    /// POST `batch` as one request. `Ok` only when the collector accepted
    /// every record; on `Err` nothing may be acknowledged.
    pub(super) fn export(&self, batch: &[QueuedMessage], ctx: &Context) -> Result<(), String> {
        let body = request(batch, ctx, Utc::now()).encode_to_vec();
        let response = self
            .client
            .post(&self.url)
            .header(reqwest::header::CONTENT_TYPE, "application/x-protobuf")
            .body(body)
            .send()
            .map_err(|e| format!("{}: {}", self.url, reqwest_error_chain(&e)))?;
        let status = response.status();
        let textual = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("text/") || t.contains("json"));
        let bytes = response
            .bytes()
            .map_err(|e| format!("{}: {}", self.url, reqwest_error_chain(&e)))?;
        if !status.is_success() {
            // The error body is a protobuf google.rpc.Status: quoted only
            // when the server answered in text.
            let detail = if textual {
                let text = String::from_utf8_lossy(&bytes);
                let text: String = text.trim().chars().take(200).collect();
                if text.is_empty() {
                    text
                } else {
                    format!(": {text}")
                }
            } else {
                String::new()
            };
            return Err(format!("{}: HTTP {status}{detail}", self.url));
        }
        accepted(&bytes, batch.len())
    }
}

/// Whether a 2xx response body accepts the whole batch of `sent` records.
pub(super) fn accepted(body: &[u8], sent: usize) -> Result<(), String> {
    if body.is_empty() {
        return Ok(());
    }
    let response = match ExportLogsServiceResponse::decode(body) {
        Ok(r) => r,
        Err(e) => {
            // A 2xx is the acknowledgement OTLP defines; an unreadable body
            // does not take it back, and refusing it would resend forever.
            log::warn!("[AUDIT] unreadable OTLP response body, taken as accepted: {e}");
            return Ok(());
        }
    };
    let Some(partial) = response.partial_success else {
        return Ok(());
    };
    let reason = partial.error_message.trim();
    if partial.rejected_log_records > 0 {
        return Err(format!(
            "the collector rejected {} of {sent} audit record(s){}",
            partial.rejected_log_records,
            if reason.is_empty() {
                String::new()
            } else {
                format!(": {reason}")
            }
        ));
    }
    if !reason.is_empty() {
        log::warn!("[AUDIT] the collector accepted the audit records with a warning: {reason}");
    }
    Ok(())
}

/// The export request for `batch`, observed at `now`.
pub(super) fn request(
    batch: &[QueuedMessage],
    ctx: &Context,
    now: DateTime<Utc>,
) -> ExportLogsServiceRequest {
    let resource = Resource {
        attributes: resource_attributes()
            .into_iter()
            .map(|(k, v)| text(k, v))
            .collect(),
        ..Default::default()
    };
    let scope = InstrumentationScope {
        name: SCOPE.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        ..Default::default()
    };
    let observed = unix_nanos(now);
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(resource),
            scope_logs: vec![ScopeLogs {
                scope: Some(scope),
                log_records: batch.iter().map(|m| record(m, ctx, observed)).collect(),
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

fn record(m: &QueuedMessage, ctx: &Context, observed: u64) -> LogRecord {
    let (severity, severity_text) = severity(m.outcome);
    let header = &ctx.header;
    let mut attributes = vec![
        text("dicom.audit.event_id", &m.event_id),
        text("dicom.audit.action", &m.action),
        int("dicom.audit.outcome", m.outcome.into()),
        text("dicom.audit.source_id", &ctx.source_id),
        text("appname", &header.app_name),
        text("hostname", &header.hostname),
        text("proc_id", &header.procid),
        text("msg_id", &header.msgid),
        int("priority", syslog::pri(m.outcome).into()),
        int("version", 1),
    ];
    // Not every event has an EventTypeCode (A.5.1).
    if !m.event_type.is_empty() {
        attributes.insert(1, text("dicom.audit.event_type", &m.event_type));
    }
    LogRecord {
        // EventDateTime: the XML was written with the row's creation time.
        time_unix_nano: unix_nanos(m.created),
        observed_time_unix_nano: observed,
        severity_number: severity as i32,
        severity_text: severity_text.to_owned(),
        body: Some(AnyValue {
            value: Some(any_value::Value::StringValue(m.xml.clone())),
        }),
        attributes,
        trace_id: id_bytes(m.trace_id.as_deref(), 16),
        span_id: id_bytes(m.span_id.as_deref(), 8),
        event_name: EVENT_NAME.to_owned(),
        ..Default::default()
    }
}

/// INFO for success, WARN for a minor failure, ERROR for a serious or major
/// one (EventOutcomeIndicator 0 / 4 / 8 / 12).
fn severity(outcome: u8) -> (SeverityNumber, &'static str) {
    match outcome {
        0 => (SeverityNumber::Info, "INFO"),
        4 => (SeverityNumber::Warn, "WARN"),
        _ => (SeverityNumber::Error, "ERROR"),
    }
}

/// A stored hex ID as the `len` bytes OTLP wants; empty (absent) when there
/// is none or it is malformed.
fn id_bytes(hex_id: Option<&str>, len: usize) -> Vec<u8> {
    hex_id
        .and_then(|h| hex::decode(h).ok())
        .filter(|b| b.len() == len && b.iter().any(|&x| x != 0))
        .unwrap_or_default()
}

fn unix_nanos(t: DateTime<Utc>) -> u64 {
    t.timestamp_nanos_opt()
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0)
}

fn text(key: &str, value: impl Into<String>) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.into())),
        }),
        ..Default::default()
    }
}

fn int(key: &str, value: i64) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(any_value::Value::IntValue(value)),
        }),
        ..Default::default()
    }
}
