use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use sha2::{Digest, Sha256};

use crate::config;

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
        let count = load_custom_certs().map(|c| c.len()).unwrap_or(0);
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
        audit_trust_change(format!(
            "Trusted certificate list cleared ({count} certificate(s) removed)"
        ));
    }
    Ok(())
}

/// Pinning or unpinning changes who this node accepts as a peer: a Security
/// Configuration alert (plan-70 §5).
fn audit_trust_change(description: String) {
    use crate::audit::{AlertKind, AlertSubject, AuditEvent, Outcome};
    crate::audit::emit(AuditEvent::security_alert(
        AlertKind::SecurityConfiguration,
        Outcome::Success,
        AlertSubject::config_file("trusted_certs.pem"),
        description,
    ));
}

pub fn import_pem_file(path: &Path) -> Result<usize, String> {
    let data = std::fs::read(path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    import_pem_data(&data)
}

pub fn import_pem_data(data: &[u8]) -> Result<usize, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(data)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Parse PEM certificates: {e}"))?;

    if certs.is_empty() {
        return Err("No PEM certificates found in selected file".to_owned());
    }

    let existing = load_custom_certs().map_err(|e| e.to_string())?;
    let existing_set: std::collections::HashSet<Vec<u8>> =
        existing.into_iter().map(|c| c.as_ref().to_vec()).collect();

    let mut blocks_to_append: Vec<String> = Vec::new();
    let mut added: Vec<String> = Vec::new();
    for cert in &certs {
        if !existing_set.contains(cert.as_ref()) {
            blocks_to_append.push(pem_block(cert.as_ref()));
            let subject = super::diagnostics::parse_cert_info(cert.as_ref())
                .map(|i| i.subject)
                .unwrap_or_else(|_| "unparsable certificate".to_owned());
            added.push(format!(
                "{subject} (SHA-256 {})",
                hex::encode(cert_fingerprint(cert))
            ));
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

    audit_trust_change(format!(
        "Certificate(s) added to the trusted list: {}",
        added.join("; ")
    ));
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
pub(super) fn load_pinned_fingerprints() -> HashSet<[u8; 32]> {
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

pub(super) fn cert_fingerprint(cert: &CertificateDer<'_>) -> [u8; 32] {
    let digest = Sha256::digest(cert.as_ref());
    let mut fp = [0u8; 32];
    fp.copy_from_slice(&digest);
    fp
}

pub(super) fn load_custom_certs() -> std::io::Result<Vec<CertificateDer<'static>>> {
    let path = trusted_certs_path();
    if !path.exists() {
        return Ok(Vec::new());
    }

    let data = std::fs::read(path)?;
    let certs = CertificateDer::pem_slice_iter(&data)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    Ok(certs)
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
