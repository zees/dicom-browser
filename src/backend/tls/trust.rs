use crate::config;

use super::diagnostics::{
    apply_dicomweb_dns_san_fallback, diagnose_dimse_certificate, diagnose_https_certificate,
    first_dns_san, looks_like_certificate_error, looks_like_tls_handshake_error,
};
use super::store::import_der_cert;
use super::types::{CertDiagnostics, CertTrustResult};

impl CertTrustResult {
    pub fn can_proceed(&self) -> bool {
        self.imported > 0
            || self.tls_server_name_updated
            || self.address_rewritten
            || self.import_error.is_none()
    }

    /// Build the status message shown after the user clicks Trust or the operation fails.
    /// `success_suffix` is appended when an action was taken, e.g. "Reconnecting..." or "Retrying connection test...".
    pub fn status_message(&self, success_suffix: &str) -> String {
        if self.can_proceed() {
            if self.imported > 0 {
                format!(
                    "Trusted {} certificate(s) locally. {success_suffix}",
                    self.imported
                )
            } else if self.address_rewritten {
                format!("Applied hostname fallback from certificate SAN. {success_suffix}")
            } else if self.tls_server_name_updated {
                format!("Applied TLS server-name fallback. {success_suffix}")
            } else {
                format!("Certificate already trusted. {success_suffix}")
            }
        } else {
            format!(
                "Could not trust certificate chain{}",
                self.import_error
                    .as_deref()
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default()
            )
        }
    }
}

pub fn apply_cert_trust(
    conn: config::Connection,
    diagnostics: &CertDiagnostics,
) -> CertTrustResult {
    let mut imported = 0usize;
    let mut import_error: Option<String> = None;
    for cert in &diagnostics.cert_chain_der {
        match import_der_cert(cert) {
            Ok(was_imported) => {
                if was_imported {
                    imported += 1;
                }
            }
            Err(e) => import_error = Some(e),
        }
    }

    let mut updated = conn;
    let mut tls_server_name_updated = false;
    let mut address_rewritten = false;

    if let config::Connection::Dimse(cfg) = &mut updated {
        let tls_name_empty = cfg
            .tls_server_name
            .as_deref()
            .map(str::trim)
            .map(|s| s.is_empty())
            .unwrap_or(true);
        let host_is_ip = diagnostics.host.parse::<std::net::IpAddr>().is_ok();
        if tls_name_empty
            && host_is_ip
            && let Some(dns) = first_dns_san(&diagnostics.info.sans)
        {
            cfg.tls_server_name = Some(dns.to_owned());
            tls_server_name_updated = true;
        }
    } else if let config::Connection::DicomWeb(cfg) = &mut updated {
        if let Ok(Some(rewritten)) =
            apply_dicomweb_dns_san_fallback(&cfg.address, &diagnostics.host, &diagnostics.info.sans)
        {
            cfg.address = rewritten;
            address_rewritten = true;
        }
    } else if let config::Connection::Fhir(cfg) = &mut updated
        && let Ok(Some(rewritten)) =
            apply_dicomweb_dns_san_fallback(&cfg.address, &diagnostics.host, &diagnostics.info.sans)
    {
        cfg.address = rewritten;
        address_rewritten = true;
    }

    CertTrustResult {
        imported,
        import_error,
        connection: updated,
        tls_server_name_updated,
        address_rewritten,
    }
}

pub fn diagnose_connection_certificate(
    conn: &config::Connection,
    error: &str,
) -> Option<CertDiagnostics> {
    match conn {
        config::Connection::DicomWeb(cfg) => {
            let is_https = cfg
                .address
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("https://");
            if is_https
                || looks_like_certificate_error(error)
                || looks_like_tls_handshake_error(error)
            {
                diagnose_https_certificate(&cfg.address).ok()
            } else {
                None
            }
        }
        config::Connection::Fhir(cfg) => {
            let is_https = cfg
                .address
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("https://");
            if is_https
                || looks_like_certificate_error(error)
                || looks_like_tls_handshake_error(error)
            {
                diagnose_https_certificate(&cfg.address).ok()
            } else {
                None
            }
        }
        config::Connection::Dimse(cfg) => {
            let dimse_tls_enabled = cfg.use_tls || cfg.address.starts_with("dimses://");
            // dicom-ul error Display messages are generic (e.g. "could not connect to server",
            // "operation timed out") and never contain TLS/cert keywords, so we cannot gate on
            // the error text for cert detection. Instead we suppress the dialog only when the
            // error is a clear DICOM-protocol rejection ("association rejected …") — those are
            // not cert issues and would loop the dialog endlessly.
            if dimse_tls_enabled && !error.to_ascii_lowercase().contains("association rejected") {
                diagnose_dimse_certificate(&cfg.address, cfg.tls_server_name.as_deref()).ok()
            } else {
                None
            }
        }
        config::Connection::FileSystem(_) => None,
    }
}
