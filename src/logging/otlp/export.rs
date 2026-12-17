//! The exporters, providers and layers of the OTLP export (plan-86 §3.2).
//!
//! The SDK's batch processors run on threads of their own, with bounded
//! queues that drop on overflow: telemetry is best-effort (decision 6),
//! which is why audit never goes this way (plan 70, decision 11).

use std::collections::HashMap;
use std::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_otlp::{LogExporter, Protocol, SpanExporter, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::Subscriber;
use tracing_subscriber::Layer;
use tracing_subscriber::registry::LookupSpan;

use super::super::{BoxedLayer, filter};
use super::{EXPORT_TIMEOUT, http_client, otlp_endpoint_policy, signal_url};
use crate::config::TelemetrySettings;

/// The running providers. Kept for the process lifetime and shut down at
/// exit, which flushes what the batch processors still hold.
pub(crate) struct OtelProviders {
    logs: Option<SdkLoggerProvider>,
    traces: Option<SdkTracerProvider>,
}

impl OtelProviders {
    /// Flush and stop both providers within `timeout` in total (decision 10),
    /// so exit never hangs on an unreachable collector.
    pub(crate) fn shutdown(&self, timeout: Duration) {
        let each = timeout / 2;
        if let Some(p) = &self.logs
            && let Err(e) = p.shutdown_with_timeout(each)
        {
            tracing::warn!("[OTLP] log export shutdown: {e}");
        }
        if let Some(p) = &self.traces
            && let Err(e) = p.shutdown_with_timeout(each)
        {
            tracing::warn!("[OTLP] span export shutdown: {e}");
        }
    }
}

/// Build the providers and their layers from `settings`. `Err` names what is
/// wrong with the configuration; nothing is exported then.
pub(crate) fn layers<S>(
    settings: &TelemetrySettings,
) -> Result<(OtelProviders, Vec<BoxedLayer<S>>), String>
where
    S: Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
{
    let endpoint = settings
        .endpoint()
        .ok_or_else(|| "no collector endpoint".to_owned())?;
    let base = otlp_endpoint_policy(endpoint, true)?;
    let client = http_client(settings.client_cert(), settings.client_key())?;
    let headers: HashMap<String, String> = settings.headers.clone().into_iter().collect();
    let level = settings.level.to_level_filter();
    let resource = resource();

    let mut providers = OtelProviders {
        logs: None,
        traces: None,
    };
    let mut layers: Vec<BoxedLayer<S>> = Vec::new();

    if settings.export_logs {
        let exporter = LogExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(signal_url(&base, "logs"))
            .with_http_client(client.clone())
            .with_headers(headers.clone())
            .with_timeout(EXPORT_TIMEOUT)
            .build()
            .map_err(|e| format!("log exporter: {e}"))?;
        let provider = SdkLoggerProvider::builder()
            .with_resource(resource.clone())
            .with_batch_exporter(exporter)
            .build();
        layers.push(
            OpenTelemetryTracingBridge::new(&provider)
                .with_filter(filter::otlp(level))
                .boxed(),
        );
        providers.logs = Some(provider);
    }

    if settings.export_traces {
        let exporter = SpanExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(signal_url(&base, "traces"))
            .with_http_client(client)
            .with_headers(headers)
            .with_timeout(EXPORT_TIMEOUT)
            .build()
            .map_err(|e| format!("span exporter: {e}"))?;
        let provider = SdkTracerProvider::builder()
            .with_resource(resource)
            .with_batch_exporter(exporter)
            .build();
        let tracer = provider.tracer("dicom_browser");
        layers.push(
            tracing_opentelemetry::layer()
                .with_tracer(tracer)
                .with_filter(filter::otlp(level))
                .boxed(),
        );
        providers.traces = Some(provider);
    }

    Ok((providers, layers))
}

/// What every exported record says about its source (decision 8). The OS
/// user is deliberately absent: personal data, and no use for diagnostics.
fn resource() -> Resource {
    Resource::builder()
        .with_service_name("dicom_browser")
        .with_attributes([
            KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
            KeyValue::new("host.name", crate::os_identity::workstation_name()),
            KeyValue::new("service.instance.id", uuid::Uuid::new_v4().to_string()),
            KeyValue::new("os.type", os_type()),
        ])
        .build()
}

/// `os.type` in the semantic conventions' spelling.
fn os_type() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}
