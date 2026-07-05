use log::debug;
use std::collections::HashSet;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use sha2::{Digest, Sha256};
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::*;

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

pub fn trusted_certs_path() -> PathBuf {
    config::config_dir().join("trusted_certs.pem")
}

pub fn count_trusted_certs() -> Result<usize, String> {
    let certs = load_custom_certs().map_err(|e| e.to_string())?;
    Ok(certs.len())
}

pub fn clear_trusted_certs() -> Result<(), String> {
    let path = trusted_certs_path();
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn import_pem_file(path: &Path) -> Result<usize, String> {
    let data = std::fs::read(path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    import_pem_data(&data)
}

pub fn import_pem_data(data: &[u8]) -> Result<usize, String> {
    let mut cursor = std::io::Cursor::new(data);
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cursor)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Parse PEM certificates: {e}"))?;

    if certs.is_empty() {
        return Err("No PEM certificates found in selected file".to_owned());
    }

    let existing = load_custom_certs().map_err(|e| e.to_string())?;
    let existing_set: std::collections::HashSet<Vec<u8>> =
        existing.into_iter().map(|c| c.as_ref().to_vec()).collect();

    let mut blocks_to_append: Vec<String> = Vec::new();
    for cert in &certs {
        if !existing_set.contains(cert.as_ref()) {
            blocks_to_append.push(pem_block(cert.as_ref()));
        }
    }

    if blocks_to_append.is_empty() {
        return Ok(0);
    }

    let bundle_path = trusted_certs_path();
    if let Some(parent) = bundle_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&bundle_path)
        .map_err(|e| format!("Open {}: {e}", bundle_path.display()))?;

    if let Ok(meta) = file.metadata()
        && meta.len() > 0
    {
        file.write_all(b"\n").map_err(|e| e.to_string())?;
    }

    for block in &blocks_to_append {
        file.write_all(block.as_bytes())
            .map_err(|e| format!("Write {}: {e}", bundle_path.display()))?;
        file.write_all(b"\n").map_err(|e| e.to_string())?;
    }

    Ok(blocks_to_append.len())
}

pub fn import_der_cert(cert_der: &[u8]) -> Result<bool, String> {
    let pem = pem_block(cert_der);
    import_pem_data(pem.as_bytes()).map(|count| count > 0)
}

/// SHA-256 fingerprints of locally pinned certificates (the contents of
/// `trusted_certs.pem`). Used by `PinnedThenWebPkiVerifier` to short-circuit
/// chain validation when the server presents a cert the user explicitly
/// trusted.
fn load_pinned_fingerprints() -> HashSet<[u8; 32]> {
    let mut set = HashSet::new();
    let Ok(certs) = load_custom_certs() else {
        return set;
    };
    for cert in certs {
        let digest = Sha256::digest(cert.as_ref());
        let mut fp = [0u8; 32];
        fp.copy_from_slice(&digest);
        set.insert(fp);
    }
    set
}

fn cert_fingerprint(cert: &CertificateDer<'_>) -> [u8; 32] {
    let digest = Sha256::digest(cert.as_ref());
    let mut fp = [0u8; 32];
    fp.copy_from_slice(&digest);
    fp
}

/// Build a rustls ClientConfig whose server-cert verifier first checks
/// whether the presented chain contains a cert the user has pinned (matched
/// by SHA-256 of its DER bytes). If so, the cert chain is accepted with no
/// further checks; otherwise we delegate to the standard webpki verifier
/// using the system root store.
///
/// This is the same approach as the "certificate pinning" mode in many
/// desktop tools — it works for self-signed leaf certs and chain certs
/// alike, without depending on the OS trust store treating user-trusted
/// non-CA certs as trust anchors (which rustls-platform-verifier on Windows
/// does not).
fn build_pinned_client_config() -> Result<ClientConfig, String> {
    let provider = Arc::new(default_crypto_provider());

    // Inner verifier: system roots only. WebPkiServerVerifier is used as the
    // fallback path when the presented chain doesn't match a pinned cert.
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    let mut added = 0usize;
    for cert in native.certs {
        if roots.add(cert).is_ok() {
            added += 1;
        }
    }
    debug!("[TLS] loaded {added} system root certificate(s)");
    let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|e| format!("Build webpki verifier: {e}"))?;

    let pinned = load_pinned_fingerprints();
    if !pinned.is_empty() {
        debug!(
            "[TLS] loaded {} pinned certificate fingerprint(s)",
            pinned.len()
        );
    }

    let verifier = Arc::new(PinnedThenWebPkiVerifier { pinned, inner });

    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls protocol versions: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();

    Ok(config)
}

/// Owned `ClientConfig` variant for callers that need to consume the config
/// (e.g. reqwest's `tls_backend_preconfigured`).
pub fn build_rustls_client_config_owned() -> Result<ClientConfig, String> {
    build_pinned_client_config()
}

/// `Arc<ClientConfig>` variant used by DIMSE associations.
pub fn build_rustls_client_config() -> Result<Arc<ClientConfig>, String> {
    Ok(Arc::new(build_pinned_client_config()?))
}

fn default_crypto_provider() -> CryptoProvider {
    if let Some(p) = CryptoProvider::get_default() {
        return (**p).clone();
    }
    rustls::crypto::aws_lc_rs::default_provider()
}

#[derive(Debug)]
struct PinnedThenWebPkiVerifier {
    pinned: HashSet<[u8; 32]>,
    inner: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for PinnedThenWebPkiVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // Match against any cert in the presented chain. Trusting the leaf
        // (self-signed dev servers) and trusting an intermediate or root (CA-
        // issued chains where the server sends the chain but we don't have
        // the CA in the OS store) both work.
        if !self.pinned.is_empty() {
            for cert in std::iter::once(end_entity).chain(intermediates.iter()) {
                if self.pinned.contains(&cert_fingerprint(cert)) {
                    return Ok(ServerCertVerified::assertion());
                }
            }
        }
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

pub fn looks_like_certificate_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("certificate")
        || m.contains("unknown issuer")
        || m.contains("self signed")
        || m.contains("invalid peer certificate")
        || m.contains("x509")
        || m.contains("cert")
}

pub fn looks_like_tls_handshake_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("tls")
        || m.contains("handshake")
        || m.contains("negotiation")
        || m.contains("alert")
        || m.contains("peer closed")
        || m.contains("unexpected eof")
}

pub fn diagnose_https_certificate(url: &str) -> Result<CertDiagnostics, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("Certificate diagnostics are only available for HTTPS URLs".to_owned());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL has no host".to_owned())?
        .to_owned();
    let port = parsed.port_or_known_default().unwrap_or(443);
    fetch_server_certificate(&host, port, &host)
}

pub fn diagnose_dimse_certificate(
    address: &str,
    tls_server_name: Option<&str>,
) -> Result<CertDiagnostics, String> {
    let addr = address
        .strip_prefix("dimse://")
        .or_else(|| address.strip_prefix("dimses://"))
        .unwrap_or(address);
    let (_, host_port) = addr
        .split_once('@')
        .ok_or_else(|| "DIMSE address must be AET@host:port".to_owned())?;

    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => {
            let parsed = p
                .parse::<u16>()
                .map_err(|_| format!("Invalid DIMSE port: {p}"))?;
            (h.trim_matches(['[', ']']).to_owned(), parsed)
        }
        None => (host_port.trim_matches(['[', ']']).to_owned(), 2762),
    };

    let server_name = tls_server_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&host)
        .to_owned();

    fetch_server_certificate(&host, port, &server_name)
}

pub fn first_dns_san(sans: &[String]) -> Option<&str> {
    sans.iter()
        .find_map(|s| s.strip_prefix("DNS:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn apply_dicomweb_dns_san_fallback(
    address: &str,
    observed_host: &str,
    sans: &[String],
) -> Result<Option<String>, String> {
    if observed_host.parse::<std::net::IpAddr>().is_err() {
        return Ok(None);
    }

    let Some(dns_name) = first_dns_san(sans) else {
        return Ok(None);
    };

    let mut url =
        reqwest::Url::parse(address).map_err(|e| format!("Invalid DICOMweb URL {address}: {e}"))?;
    if url.scheme() != "https" {
        return Ok(None);
    }

    url.set_host(Some(dns_name))
        .map_err(|_| format!("Invalid DNS SAN host: {dns_name}"))?;

    let rewritten = url.to_string();
    if rewritten == address {
        Ok(None)
    } else {
        Ok(Some(rewritten))
    }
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

pub fn parse_cert_info(cert_der: &[u8]) -> Result<CertInfo, String> {
    let (_, cert) =
        X509Certificate::from_der(cert_der).map_err(|e| format!("Parse certificate: {e}"))?;

    let subject = cert.subject().to_string();
    let issuer = cert.issuer().to_string();
    let not_before = cert
        .validity()
        .not_before
        .to_rfc2822()
        .map_err(|e| format!("Format not_before: {e}"))?;
    let not_after = cert
        .validity()
        .not_after
        .to_rfc2822()
        .map_err(|e| format!("Format not_after: {e}"))?;

    let mut sans = Vec::new();
    if let Ok(Some(ext)) = cert.subject_alternative_name() {
        for gn in &ext.value.general_names {
            match gn {
                GeneralName::DNSName(name) => sans.push(format!("DNS:{name}")),
                GeneralName::IPAddress(bytes) => {
                    let ip = match bytes.len() {
                        4 => std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])
                            .to_string(),
                        16 => {
                            let mut b = [0u8; 16];
                            b.copy_from_slice(bytes);
                            std::net::Ipv6Addr::from(b).to_string()
                        }
                        _ => hex::encode(bytes),
                    };
                    sans.push(format!("IP:{ip}"));
                }
                GeneralName::URI(uri) => sans.push(format!("URI:{uri}")),
                GeneralName::RFC822Name(name) => sans.push(format!("EMAIL:{name}")),
                _ => {}
            }
        }
    }

    let digest = Sha256::digest(cert_der);
    let raw = hex::encode(digest);
    let mut fp = String::with_capacity(raw.len() + (raw.len() / 2));
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && i % 2 == 0 {
            fp.push(':');
        }
        fp.push(ch.to_ascii_uppercase());
    }

    Ok(CertInfo {
        subject: subject.clone(),
        issuer: issuer.clone(),
        not_before,
        not_after,
        sans,
        fingerprint_sha256: fp,
        is_self_signed: subject == issuer,
    })
}

fn load_custom_certs() -> std::io::Result<Vec<CertificateDer<'static>>> {
    let path = trusted_certs_path();
    if !path.exists() {
        return Ok(Vec::new());
    }

    let data = std::fs::read(path)?;
    let mut cursor = std::io::Cursor::new(data);
    let certs = rustls_pemfile::certs(&mut cursor)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    Ok(certs)
}

fn fetch_server_certificate(
    host: &str,
    port: u16,
    server_name: &str,
) -> Result<CertDiagnostics, String> {
    let collected: Arc<Mutex<Option<Vec<Vec<u8>>>>> = Arc::new(Mutex::new(None));
    let verifier = Arc::new(CertCollector {
        collected: Arc::clone(&collected),
    });

    let config = ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();

    let addr = format!("{host}:{port}");
    let mut stream =
        std::net::TcpStream::connect(&addr).map_err(|e| format!("Connect {addr}: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| format!("Set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| format!("Set write timeout: {e}"))?;

    let name = ServerName::try_from(server_name.to_owned())
        .map_err(|_| format!("Invalid server name: {server_name}"))?;
    let mut conn = rustls::ClientConnection::new(Arc::new(config), name)
        .map_err(|e| format!("TLS client: {e}"))?;

    for _ in 0..8 {
        if !conn.is_handshaking() {
            break;
        }
        let _ = conn.complete_io(&mut stream);
        if collected.lock().ok().and_then(|g| g.clone()).is_some() {
            break;
        }
    }

    let chain = collected
        .lock()
        .map_err(|_| "Certificate collector lock poisoned".to_owned())?
        .clone()
        .ok_or_else(|| "No certificate received from server".to_owned())?;

    let leaf = chain
        .first()
        .cloned()
        .ok_or_else(|| "No leaf certificate received".to_owned())?;
    let info = parse_cert_info(&leaf)?;

    Ok(CertDiagnostics {
        host: host.to_owned(),
        port,
        cert_chain_der: chain,
        info,
    })
}

fn pem_block(cert_der: &[u8]) -> String {
    let b64 = base64_encode(cert_der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0usize;
    while i < data.len() {
        let b0 = data[i];
        let b1 = if i + 1 < data.len() { data[i + 1] } else { 0 };
        let b2 = if i + 2 < data.len() { data[i + 2] } else { 0 };

        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < data.len() {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < data.len() {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

#[derive(Debug)]
struct CertCollector {
    collected: Arc<Mutex<Option<Vec<Vec<u8>>>>>,
}

impl ServerCertVerifier for CertCollector {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let mut chain = vec![end_entity.as_ref().to_vec()];
        chain.extend(intermediates.iter().map(|c| c.as_ref().to_vec()));
        if let Ok(mut lock) = self.collected.lock() {
            *lock = Some(chain);
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ED25519,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
        ]
    }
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
