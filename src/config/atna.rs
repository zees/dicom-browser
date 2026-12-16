//! `[atna]` in `settings.toml`: IHE ATNA audit trail and node authentication
//! (plan-70 §2).

use serde::{Deserialize, Serialize};

/// How audit messages reach the Audit Record Repository (plan-70 decision 3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditTransport {
    /// Syslog over TLS (RFC 5425). Mutually authenticated, like every node.
    #[default]
    Tls,
    /// Syslog over UDP (RFC 5426). Unprotected, and messages over the path
    /// MTU may be truncated; offered for repositories that only listen on UDP.
    Udp,
}

impl AuditTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tls => "Syslog over TLS (RFC 5425)",
            Self::Udp => "Syslog over UDP (RFC 5426, unprotected)",
        }
    }

    /// The port an Audit Record Repository listens on for this transport.
    pub fn default_port(self) -> u16 {
        match self {
            Self::Tls => 6514,
            Self::Udp => 514,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AtnaSettings {
    /// ATNA mode (plan-70 decision 1). Off: no audit message is produced.
    pub enabled: bool,
    /// Audit Record Repository host name or IP address.
    pub arr_host: String,
    pub arr_port: u16,
    pub transport: AuditTransport,
    /// PEM client certificate (chain) presented to the repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_client_cert: Option<String>,
    /// PEM private key for `tls_client_cert`; `None`: it is in the same file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_client_key: Option<String>,
    /// AuditSourceIdentification/@AuditSourceID; `None`: the host name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit_source_id: Option<String>,
    /// AuditSourceIdentification/@AuditEnterpriseSiteID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enterprise_site_id: Option<String>,
    /// Syslog MSGID. ITI TF-2 (rev. 20.2) §3.20.4.1.2 prescribes
    /// `IHE+RFC-3881`; configurable for repositories that expect otherwise.
    pub msgid: String,
    /// Audit viewing a series (*DICOM Instances Accessed*, plan-70 decision 7).
    pub audit_viewing: bool,
    /// Most messages kept while the repository is unreachable; beyond it the
    /// oldest are dropped and counted (plan-70 decision 4).
    pub queue_cap: u64,
}

pub const DEFAULT_AUDIT_MSGID: &str = "IHE+RFC-3881";
pub const DEFAULT_AUDIT_QUEUE_CAP: u64 = 100_000;

impl Default for AtnaSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            arr_host: String::new(),
            arr_port: AuditTransport::Tls.default_port(),
            transport: AuditTransport::Tls,
            tls_client_cert: None,
            tls_client_key: None,
            audit_source_id: None,
            enterprise_site_id: None,
            msgid: DEFAULT_AUDIT_MSGID.to_owned(),
            audit_viewing: false,
            queue_cap: DEFAULT_AUDIT_QUEUE_CAP,
        }
    }
}

impl AtnaSettings {
    /// The repository address, when one is configured.
    pub fn arr_address(&self) -> Option<(&str, u16)> {
        let host = self.arr_host.trim();
        (!host.is_empty() && self.arr_port != 0).then_some((host, self.arr_port))
    }

    /// The configured client certificate path, trimmed; `None` when unset.
    pub fn client_cert(&self) -> Option<&str> {
        self.tls_client_cert
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn client_key(&self) -> Option<&str> {
        self.tls_client_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Everything that is wrong with this configuration for ATNA mode, as
    /// sentences for the settings page; empty when it can run.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.arr_address().is_none() {
            out.push("No Audit Record Repository host and port.".to_owned());
        }
        if self.transport == AuditTransport::Tls && self.client_cert().is_none() {
            out.push(
                "No client certificate: the repository link must be mutually authenticated \
                 (ITI-19)."
                    .to_owned(),
            );
        }
        if self.msgid.trim().is_empty() {
            out.push("The syslog MSGID is empty.".to_owned());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_table_and_partial_table_load_with_defaults() {
        let s: AtnaSettings = toml::from_str("enabled = true\narr_host = \"arr\"\n").unwrap();
        assert!(s.enabled);
        assert_eq!(s.arr_port, 6514);
        assert_eq!(s.transport, AuditTransport::Tls);
        assert_eq!(s.msgid, "IHE+RFC-3881");
        assert_eq!(s.queue_cap, 100_000);
        let s: AtnaSettings = toml::from_str("transport = \"udp\"\n").unwrap();
        assert_eq!(s.transport, AuditTransport::Udp);
    }

    #[test]
    fn problems_name_what_is_missing() {
        let mut s = AtnaSettings::default();
        assert_eq!(s.problems().len(), 2, "{:?}", s.problems());
        s.arr_host = "arr.example".to_owned();
        s.tls_client_cert = Some(" /pki/client.pem ".to_owned());
        assert!(s.problems().is_empty());
        s.tls_client_cert = Some("  ".to_owned());
        s.transport = AuditTransport::Udp;
        assert!(s.problems().is_empty(), "UDP needs no identity");
    }
}
