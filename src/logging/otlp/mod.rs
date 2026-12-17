//! Optional OTLP export of diagnostics (plan-86 step 3): logs and spans to an
//! OpenTelemetry collector over OTLP/HTTP with protobuf.
//!
//! This part is always compiled. It holds the pieces plan 70's OTLP audit
//! transport and the settings page share: the endpoint policy, the HTTP
//! client and the Test probe. The exporters, the providers and the layers
//! are in [`export`], behind the `otlp` cargo feature (decision 11).

#[cfg(feature = "otlp")]
mod export;
#[cfg(test)]
mod tests;

#[cfg(feature = "otlp")]
pub(super) use export::{OtelProviders, layers};

use std::time::Duration;

use reqwest::Url;
use reqwest::blocking::Client;

use crate::backend::dicomweb::http::{HttpAuth, build_http_client, reqwest_error_chain};
use crate::config::TelemetrySettings;

/// How long one export request may take. The batch threads wait for it, the
/// UI never does.
pub(crate) const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);

/// Check a collector base URL (plan-86 decision 5): `https://` is required.
/// Plain `http://` passes only for a collector on this machine, and only when
/// `allow_loopback_http` is set (diagnostics, for a local Jaeger during
/// development); plan 70's audit transport passes `false`.
pub(crate) fn otlp_endpoint_policy(
    endpoint: &str,
    allow_loopback_http: bool,
) -> Result<Url, String> {
    let url = Url::parse(endpoint.trim())
        .map_err(|e| format!("\"{}\" is not a URL: {e}", endpoint.trim()))?;
    if url.host_str().is_none_or(str::is_empty) {
        return Err(format!("\"{url}\" names no host"));
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if allow_loopback_http && is_loopback(&url) => Ok(url),
        "http" if allow_loopback_http => Err(
            "Plain http is allowed only for a collector on this machine (localhost); \
             use https:// for any other host"
                .to_owned(),
        ),
        "http" => Err("The collector must be reached over https://".to_owned()),
        other => Err(format!(
            "Unsupported scheme \"{other}\": OTLP/HTTP needs https://"
        )),
    }
}

fn is_loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or("").trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The URL of one signal under a collector base URL: `{base}/v1/{signal}`,
/// keeping a path prefix the base may have (a collector behind a proxy).
pub(crate) fn signal_url(base: &Url, signal: &str) -> String {
    format!("{}/v1/{signal}", base.as_str().trim_end_matches('/'))
}

/// The resource every OTLP export of this process carries (decision 8): the
/// diagnostics and plan 70's audit transport, so one `service.instance.id`
/// ties an audit record to the logs and spans of the same run. The OS user is
/// deliberately absent: personal data, and no use for diagnostics.
#[cfg(feature = "otlp")]
pub(crate) fn resource_attributes() -> Vec<(&'static str, String)> {
    static INSTANCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let instance = INSTANCE.get_or_init(|| uuid::Uuid::new_v4().to_string());
    let os_type = match std::env::consts::OS {
        // The semantic conventions' spelling.
        "macos" => "darwin",
        other => other,
    };
    vec![
        ("service.name", "dicom_browser".to_owned()),
        ("service.version", env!("CARGO_PKG_VERSION").to_owned()),
        ("host.name", crate::os_identity::workstation_name()),
        ("service.instance.id", instance.clone()),
        ("os.type", os_type.to_owned()),
    ]
}

/// The trace and span IDs (lowercase hex) of the current span, while the
/// span export is on; `None` otherwise. Plan 70 stores them with each audit
/// message so its OTLP record links to the trace of the work that caused it.
pub(crate) fn current_trace_ids() -> Option<(String, String)> {
    #[cfg(feature = "otlp")]
    {
        use opentelemetry::trace::TraceContextExt as _;
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;
        let cx = tracing::Span::current().context();
        let span = cx.span();
        let sc = span.span_context();
        sc.is_valid()
            .then(|| (sc.trace_id().to_string(), sc.span_id().to_string()))
    }
    #[cfg(not(feature = "otlp"))]
    None
}

/// The HTTP client toward a collector: the same TLS setup as every connection
/// (pinned certificates, system roots, mutual TLS with the given identity).
/// Unlike a connection's client, an unusable identity is an error here, not a
/// warning: the collector would refuse every request anyway.
pub(crate) fn http_client(cert: Option<&str>, key: Option<&str>) -> Result<Client, String> {
    if let Some(cert) = cert {
        crate::backend::tls::load_client_identity(cert, key)
            .map_err(|e| format!("Client certificate: {e}"))?;
    }
    let auth = HttpAuth {
        jwt_token: None,
        client_cert: cert.map(str::to_owned),
        client_key: key.map(str::to_owned),
    };
    Ok(build_http_client(EXPORT_TIMEOUT, &auth))
}

/// The settings page's Test (plan-86 §3.3): an empty export request to each
/// enabled signal, through the same policy, client and headers the export
/// would use. An empty request is a valid one, so a 2xx proves the URL, TLS,
/// the identity and the headers without adding records to the collector.
/// Blocking; run it off the UI thread.
pub fn probe(settings: &TelemetrySettings) -> Result<String, String> {
    let endpoint = settings
        .endpoint()
        .ok_or_else(|| "No collector endpoint is set".to_owned())?;
    let base = otlp_endpoint_policy(endpoint, true)?;
    let client = http_client(settings.client_cert(), settings.client_key())?;
    let signals: Vec<&str> = [
        (settings.export_logs, "logs"),
        (settings.export_traces, "traces"),
    ]
    .into_iter()
    .filter_map(|(on, s)| on.then_some(s))
    .collect();
    if signals.is_empty() {
        return Err("Neither logs nor traces are exported".to_owned());
    }
    let mut accepted = Vec::new();
    for signal in signals {
        let url = signal_url(&base, signal);
        let mut request = client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/x-protobuf")
            .body(Vec::new());
        for (name, value) in &settings.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request
            .send()
            .map_err(|e| format!("{url}: {}", reqwest_error_chain(&e)))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().unwrap_or_default();
            let body = body.trim();
            let detail = if body.is_empty() {
                String::new()
            } else {
                format!(": {}", body.chars().take(200).collect::<String>())
            };
            return Err(format!("{url}: HTTP {status}{detail}"));
        }
        accepted.push(format!("{signal} {}", status.as_u16()));
    }
    Ok(format!("The collector accepted: {}", accepted.join(", ")))
}
