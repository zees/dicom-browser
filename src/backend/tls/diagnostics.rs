use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::*;

use super::types::{CertDiagnostics, CertInfo};

pub fn looks_like_certificate_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("certificate")
        || m.contains("unknown issuer")
        || m.contains("self signed")
        || m.contains("invalid peer certificate")
        || m.contains("x509")
        || m.contains("cert")
}

/// True when a TLS failure looks like the peer demanding a client certificate.
/// rustls surfaces the server's fatal alert as `AlertReceived(...)`: TLS 1.3
/// servers send `certificate_required`, TLS 1.2 servers typically
/// `handshake_failure` or `bad_certificate` once the empty Certificate message
/// arrives.
pub fn looks_like_client_cert_required(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("certificate required")
        || m.contains("certificaterequired")
        || m.contains("handshake failure")
        || m.contains("handshakefailure")
        || m.contains("bad certificate")
        || m.contains("badcertificate")
        || m.contains("access denied")
        || m.contains("accessdenied")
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
