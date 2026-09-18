use std::path::Path;

use log::debug;
use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use super::diagnostics::parse_cert_info;
use super::types::CertInfo;

/// A client certificate chain (leaf first) with its private key, ready to be
/// handed to rustls' `with_client_auth_cert` for mutual TLS.
#[derive(Debug)]
pub struct ClientIdentity {
    pub cert_chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

const PKCS12_HINT: &str = " — this looks like a PKCS#12 archive (.pfx/.p12), which is not supported; convert it first: openssl pkcs12 -in id.pfx -nodes -out id.pem";
const DER_HINT: &str = " — this looks like a DER-encoded certificate; convert it first: openssl x509 -inform der -in cert.der -out cert.pem";
const ENCRYPTED_KEY_HINT: &str = " — encrypted private keys are not supported; decrypt it first: openssl pkcs8 -topk8 -nocrypt -in key.pem -out key-nocrypt.pem";

/// Load a PEM client certificate chain and its private key.
///
/// `key_path` may be omitted when the key sits in the certificate file
/// (combined PEM). Only unencrypted keys are supported — PKCS#8, PKCS#1 and
/// SEC1, i.e. whatever `PrivateKeyDer::from_pem_slice` understands.
pub fn load_client_identity(
    cert_path: &str,
    key_path: Option<&str>,
) -> Result<ClientIdentity, String> {
    let cert_path = Path::new(cert_path.trim());
    let cert_data = read_file(cert_path, "client certificate")?;
    let cert_chain = parse_cert_chain(&cert_data, cert_path)?;

    let (key_data, key_source) = match key_path.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => {
            let p = Path::new(p);
            (read_file(p, "client key")?, p.to_path_buf())
        }
        None => (cert_data, cert_path.to_path_buf()),
    };
    let key = parse_private_key(&key_data, &key_source)?;

    match parse_cert_info(cert_chain[0].as_ref()) {
        Ok(info) => debug!(
            "[TLS] client identity from {}: subject={} issuer={} not_after={} ({} cert(s) in chain)",
            cert_path.display(),
            info.subject,
            info.issuer,
            info.not_after,
            cert_chain.len()
        ),
        Err(e) => debug!(
            "[TLS] client identity from {} loaded, but the leaf could not be parsed: {e}",
            cert_path.display()
        ),
    }

    Ok(ClientIdentity { cert_chain, key })
}

/// Leaf-certificate details for display next to the file picker. Does not read
/// the private key, so it stays cheap and never reports key problems.
pub fn describe_client_identity(cert_path: &str) -> Result<CertInfo, String> {
    let cert_path = Path::new(cert_path.trim());
    let cert_data = read_file(cert_path, "client certificate")?;
    let chain = parse_cert_chain(&cert_data, cert_path)?;
    parse_cert_info(chain[0].as_ref())
}

fn read_file(path: &Path, what: &str) -> Result<Vec<u8>, String> {
    if path.as_os_str().is_empty() {
        return Err(format!("No {what} file configured"));
    }
    std::fs::read(path).map_err(|e| format!("Read {what} {}: {e}", path.display()))
}

/// Parse every PEM certificate in `data`, keeping file order — rustls expects
/// the leaf first, followed by any intermediates.
fn parse_cert_chain(data: &[u8], path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(data)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Parse client certificate {}: {e}", path.display()))?;

    if certs.is_empty() {
        return Err(format!(
            "No PEM certificate found in {}{}",
            path.display(),
            binary_format_hint(data).unwrap_or("")
        ));
    }
    Ok(certs)
}

fn parse_private_key(data: &[u8], path: &Path) -> Result<PrivateKeyDer<'static>, String> {
    PrivateKeyDer::from_pem_slice(data).map_err(|e| match e {
        pem::Error::NoItemsFound => {
            let hint = if is_encrypted_key(data) {
                ENCRYPTED_KEY_HINT
            } else {
                binary_format_hint(data).unwrap_or("")
            };
            format!("No PEM private key found in {}{hint}", path.display())
        }
        e => format!("Parse client key {}: {e}", path.display()),
    })
}

fn is_encrypted_key(data: &[u8]) -> bool {
    let head = &data[..data.len().min(4096)];
    let Ok(text) = std::str::from_utf8(head) else {
        return false;
    };
    text.contains("ENCRYPTED PRIVATE KEY") || text.contains("Proc-Type: 4,ENCRYPTED")
}

/// Recognize the two binary formats users most often reach for by mistake, so
/// the error names the conversion instead of just "no PEM found". Both are DER
/// `SEQUENCE`s with a two-byte length; a PKCS#12 archive starts with its
/// version `INTEGER`, an X.509 certificate with the `tbsCertificate` `SEQUENCE`.
fn binary_format_hint(data: &[u8]) -> Option<&'static str> {
    if !data.starts_with(&[0x30, 0x82]) {
        return None;
    }
    match data.get(4) {
        Some(0x02) => Some(PKCS12_HINT),
        Some(0x30) => Some(DER_HINT),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestIdentity {
        cert_pem: String,
        key_pem: String,
    }

    fn generate_identity() -> TestIdentity {
        let key_pair = rcgen::KeyPair::generate().expect("generate key pair");
        let params =
            rcgen::CertificateParams::new(vec!["dicom-browser-test".to_owned()]).expect("params");
        let cert = params.self_signed(&key_pair).expect("self-sign");
        TestIdentity {
            cert_pem: cert.pem(),
            key_pem: key_pair.serialize_pem(),
        }
    }

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dicom-browser-identity-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write(dir: &Path, name: &str, contents: &[u8]) -> String {
        let path = dir.join(name);
        std::fs::write(&path, contents).expect("write temp file");
        path.display().to_string()
    }

    #[test]
    fn loads_separate_cert_and_key_files() {
        let id = generate_identity();
        let dir = temp_dir();
        let cert = write(&dir, "split-cert.pem", id.cert_pem.as_bytes());
        let key = write(&dir, "split-key.pem", id.key_pem.as_bytes());

        let loaded = load_client_identity(&cert, Some(&key)).expect("load identity");
        assert_eq!(loaded.cert_chain.len(), 1);
    }

    #[test]
    fn loads_combined_pem_without_key_path() {
        let id = generate_identity();
        let dir = temp_dir();
        let combined = format!("{}{}", id.cert_pem, id.key_pem);
        let path = write(&dir, "combined.pem", combined.as_bytes());

        let loaded = load_client_identity(&path, None).expect("load combined identity");
        assert_eq!(loaded.cert_chain.len(), 1);
    }

    #[test]
    fn empty_key_path_falls_back_to_cert_file() {
        let id = generate_identity();
        let dir = temp_dir();
        let combined = format!("{}{}", id.cert_pem, id.key_pem);
        let path = write(&dir, "combined-blank-key.pem", combined.as_bytes());

        // The UI stores "no key file" as an empty string, not as None.
        load_client_identity(&path, Some("   ")).expect("load with blank key path");
    }

    #[test]
    fn cert_only_file_without_key_is_an_error() {
        let id = generate_identity();
        let dir = temp_dir();
        let path = write(&dir, "cert-only.pem", id.cert_pem.as_bytes());

        let err = load_client_identity(&path, None).expect_err("cert-only must fail");
        assert!(err.contains("No PEM private key found"), "{err}");
    }

    #[test]
    fn encrypted_key_names_the_conversion() {
        let id = generate_identity();
        let dir = temp_dir();
        let cert = write(&dir, "enc-cert.pem", id.cert_pem.as_bytes());
        let key = write(
            &dir,
            "enc-key.pem",
            b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nQUJD\n-----END ENCRYPTED PRIVATE KEY-----\n",
        );

        let err = load_client_identity(&cert, Some(&key)).expect_err("encrypted key must fail");
        assert!(err.contains("openssl pkcs8"), "{err}");
    }

    #[test]
    fn pkcs12_archive_names_the_conversion() {
        let dir = temp_dir();
        // Minimal PKCS#12 shape: SEQUENCE (2-byte length) whose first element
        // is the version INTEGER.
        let pfx = [0x30u8, 0x82, 0x01, 0x00, 0x02, 0x01, 0x03];
        let path = write(&dir, "id.pfx", &pfx);

        let err = load_client_identity(&path, None).expect_err("pkcs12 must fail");
        assert!(err.contains("PKCS#12"), "{err}");
        assert!(err.contains("openssl pkcs12"), "{err}");
    }

    #[test]
    fn der_certificate_names_the_conversion() {
        let dir = temp_dir();
        // SEQUENCE (2-byte length) whose first element is the tbsCertificate
        // SEQUENCE.
        let der = [0x30u8, 0x82, 0x01, 0x00, 0x30, 0x82, 0x00, 0xf0];
        let path = write(&dir, "cert.der", &der);

        let err = load_client_identity(&path, None).expect_err("DER cert must fail");
        assert!(err.contains("openssl x509"), "{err}");
    }

    #[test]
    fn garbage_file_is_rejected() {
        let dir = temp_dir();
        let path = write(&dir, "garbage.pem", b"not a certificate at all\n");

        let err = load_client_identity(&path, None).expect_err("garbage must fail");
        assert!(err.contains("No PEM certificate found"), "{err}");
    }

    #[test]
    fn missing_file_reports_the_path() {
        let dir = temp_dir();
        let missing = dir.join("does-not-exist.pem").display().to_string();

        let err = load_client_identity(&missing, None).expect_err("missing file must fail");
        assert!(err.contains("does-not-exist.pem"), "{err}");
    }

    #[test]
    fn describe_reports_the_leaf_subject() {
        let id = generate_identity();
        let dir = temp_dir();
        let path = write(&dir, "describe.pem", id.cert_pem.as_bytes());

        let info = describe_client_identity(&path).expect("describe identity");
        assert!(!info.not_after.is_empty());
    }

    #[test]
    fn identity_builds_a_usable_rustls_config() {
        let id = generate_identity();
        let dir = temp_dir();
        let cert = write(&dir, "config-cert.pem", id.cert_pem.as_bytes());
        let key = write(&dir, "config-key.pem", id.key_pem.as_bytes());

        let identity = load_client_identity(&cert, Some(&key)).expect("load identity");
        super::super::build_rustls_client_config(Some(identity))
            .expect("build client config with identity");
    }
}
