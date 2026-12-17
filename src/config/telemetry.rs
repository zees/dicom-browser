//! `[telemetry]` in `settings.toml`: optional OTLP export of diagnostics
//! (plan-86 decision 4). Read once at startup, like the log level.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::LogLevel;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetrySettings {
    /// Collector base URL, e.g. `https://otel.site.local:4318`. `/v1/logs` and
    /// `/v1/traces` are appended. Unset: nothing is exported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otlp_endpoint: Option<String>,
    pub export_logs: bool,
    pub export_traces: bool,
    /// Filter level of the export, with the file's per-target rules
    /// (plan-86 decision 3).
    pub level: LogLevel,
    /// PEM client certificate (chain) presented to the collector.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_client_cert: Option<String>,
    /// PEM private key for `tls_client_cert`; `None`: it is in the same file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_client_key: Option<String>,
    /// Extra HTTP headers on every export request, e.g. a tenant or API-key
    /// header a collector requires.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl Default for TelemetrySettings {
    fn default() -> Self {
        Self {
            otlp_endpoint: None,
            export_logs: true,
            export_traces: true,
            level: LogLevel::Info,
            tls_client_cert: None,
            tls_client_key: None,
            headers: BTreeMap::new(),
        }
    }
}

impl TelemetrySettings {
    /// The configured endpoint, trimmed; `None` when export is off.
    pub fn endpoint(&self) -> Option<&str> {
        non_blank(&self.otlp_endpoint)
    }

    pub fn client_cert(&self) -> Option<&str> {
        non_blank(&self.tls_client_cert)
    }

    pub fn client_key(&self) -> Option<&str> {
        non_blank(&self.tls_client_key)
    }

    /// Whether anything would be exported.
    pub fn is_active(&self) -> bool {
        self.endpoint().is_some() && (self.export_logs || self.export_traces)
    }
}

fn non_blank(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_table_exports_nothing_and_a_partial_one_keeps_defaults() {
        let s = TelemetrySettings::default();
        assert!(!s.is_active());

        let s: TelemetrySettings = toml::from_str(
            "otlp_endpoint = \"https://otel:4318\"\n[headers]\nx-tenant = \"site-a\"\n",
        )
        .unwrap();
        assert!(s.is_active());
        assert!(s.export_logs && s.export_traces);
        assert_eq!(s.level, LogLevel::Info);
        assert_eq!(s.headers["x-tenant"], "site-a");

        let off: TelemetrySettings =
            toml::from_str("otlp_endpoint = \"  \"\nexport_logs = true\n").unwrap();
        assert!(!off.is_active(), "a blank endpoint is no endpoint");
    }

    #[test]
    fn defaults_are_not_written_back() {
        let text = toml::to_string_pretty(&TelemetrySettings::default()).unwrap();
        assert!(!text.contains("otlp_endpoint"), "{text}");
        assert!(!text.contains("headers"), "{text}");
    }
}
