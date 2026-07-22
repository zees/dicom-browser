use std::fmt;

use crate::config;

#[derive(Debug, Clone)]
pub struct CertInfo {
    pub subject: String,
    pub issuer: String,
    pub not_before: String,
    pub not_after: String,
    pub sans: Vec<String>,
    pub fingerprint_sha256: String,
    pub is_self_signed: bool,
}

#[derive(Debug, Clone)]
pub struct CertDiagnostics {
    pub host: String,
    pub port: u16,
    pub cert_chain_der: Vec<Vec<u8>>,
    pub info: CertInfo,
}

pub struct CertTrustResult {
    pub imported: usize,
    pub import_error: Option<String>,
    pub connection: config::Connection,
    /// DIMSE `tls_server_name` was populated from a DNS SAN.
    pub tls_server_name_updated: bool,
    /// DICOMweb address was rewritten to use a DNS SAN hostname.
    pub address_rewritten: bool,
}

impl fmt::Display for CertInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "subject={} issuer={} not_before={} not_after={} fp={}",
            self.subject, self.issuer, self.not_before, self.not_after, self.fingerprint_sha256
        )
    }
}
