use std::collections::HashSet;
use std::sync::Arc;

use log::debug;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

use super::identity::ClientIdentity;
use super::store::{cert_fingerprint, load_pinned_fingerprints};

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
///
/// `identity` turns the connection into mutual TLS: rustls presents the
/// certificate when the server sends a CertificateRequest.
fn build_pinned_client_config(identity: Option<ClientIdentity>) -> Result<ClientConfig, String> {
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

    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls protocol versions: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier);

    let config = match identity {
        Some(id) => {
            debug!(
                "[TLS] presenting client certificate ({} cert(s) in chain)",
                id.cert_chain.len()
            );
            builder
                .with_client_auth_cert(id.cert_chain, id.key)
                .map_err(|e| format!("Use client certificate: {e}"))?
        }
        None => builder.with_no_client_auth(),
    };

    Ok(config)
}

/// Owned `ClientConfig` variant for callers that need to consume the config
/// (e.g. reqwest's `tls_backend_preconfigured`).
pub fn build_rustls_client_config_owned(
    identity: Option<ClientIdentity>,
) -> Result<ClientConfig, String> {
    build_pinned_client_config(identity)
}

/// `Arc<ClientConfig>` variant used by DIMSE associations.
pub fn build_rustls_client_config(
    identity: Option<ClientIdentity>,
) -> Result<Arc<ClientConfig>, String> {
    Ok(Arc::new(build_pinned_client_config(identity)?))
}

pub(super) fn default_crypto_provider() -> CryptoProvider {
    if let Some(p) = CryptoProvider::get_default() {
        return (**p).clone();
    }
    rustls::crypto::aws_lc_rs::default_provider()
}

/// Whether `now` lies within the certificate's validity period. The error
/// names both times, so the certificate prompt shows why a trusted
/// certificate was refused.
pub(super) fn check_validity_period(
    cert: &CertificateDer<'_>,
    now: UnixTime,
) -> Result<(), rustls::Error> {
    use rustls::CertificateError;
    use x509_parser::prelude::{FromDer, X509Certificate};

    let (_, parsed) = X509Certificate::from_der(cert.as_ref())
        .map_err(|_| rustls::Error::InvalidCertificate(CertificateError::BadEncoding))?;
    let at =
        |secs: i64| UnixTime::since_unix_epoch(std::time::Duration::from_secs(secs.max(0) as u64));
    let validity = parsed.validity();
    let now_secs = now.as_secs() as i64;
    if now_secs > validity.not_after.timestamp() {
        return Err(rustls::Error::InvalidCertificate(
            CertificateError::ExpiredContext {
                time: now,
                not_after: at(validity.not_after.timestamp()),
            },
        ));
    }
    if now_secs < validity.not_before.timestamp() {
        return Err(rustls::Error::InvalidCertificate(
            CertificateError::NotValidYetContext {
                time: now,
                not_before: at(validity.not_before.timestamp()),
            },
        ));
    }
    Ok(())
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
        //
        // A pin replaces the chain-of-trust check, not the validity period
        // (plan-70 decision 10): the leaf must be current, and so must the
        // pinned certificate when it is not the leaf.
        if !self.pinned.is_empty() {
            for cert in std::iter::once(end_entity).chain(intermediates.iter()) {
                if self.pinned.contains(&cert_fingerprint(cert)) {
                    check_validity_period(end_entity, now)?;
                    check_validity_period(cert, now)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A self-signed certificate valid from 1 January of `from` to 1 January
    /// of `to`.
    fn cert_valid(from: i32, to: i32) -> CertificateDer<'static> {
        let mut params = rcgen::CertificateParams::new(vec!["pacs.test".to_owned()]).unwrap();
        params.not_before = rcgen::date_time_ymd(from, 1, 1);
        params.not_after = rcgen::date_time_ymd(to, 1, 1);
        let key = rcgen::KeyPair::generate().unwrap();
        params.self_signed(&key).unwrap().der().clone()
    }

    /// A verifier that trusts `pinned` and nothing else from the system: the
    /// webpki fallback gets the pinned certificate as its only root, which it
    /// never reaches for a pinned chain.
    fn verifier_pinning(pinned: &CertificateDer<'_>) -> PinnedThenWebPkiVerifier {
        let provider = Arc::new(default_crypto_provider());
        let mut roots = RootCertStore::empty();
        roots.add(pinned.clone().into_owned()).unwrap();
        let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .unwrap();
        PinnedThenWebPkiVerifier {
            pinned: HashSet::from([cert_fingerprint(pinned)]),
            inner,
        }
    }

    fn verify_at(
        cert: &CertificateDer<'_>,
        secs: u64,
    ) -> Result<ServerCertVerified, rustls::Error> {
        verifier_pinning(cert).verify_server_cert(
            cert,
            &[],
            &ServerName::try_from("pacs.test").unwrap(),
            &[],
            UnixTime::since_unix_epoch(std::time::Duration::from_secs(secs)),
        )
    }

    /// 2027-01-15: a fixed clock, so the tests never age.
    const NOW: u64 = 1_800_000_000;

    #[test]
    fn a_current_pinned_certificate_is_accepted() {
        let cert = cert_valid(2020, 2090);
        assert!(verify_at(&cert, NOW).is_ok());
    }

    #[test]
    fn an_expired_pinned_certificate_is_refused() {
        let cert = cert_valid(2020, 2021);
        let err = verify_at(&cert, NOW).unwrap_err();
        assert!(
            matches!(
                err,
                rustls::Error::InvalidCertificate(rustls::CertificateError::ExpiredContext { .. })
            ),
            "{err:?}"
        );
        // The prompt's trigger still recognises it as a certificate problem.
        assert!(
            super::super::looks_like_certificate_error(&err.to_string()),
            "{err}"
        );
    }

    #[test]
    fn a_pinned_certificate_not_yet_valid_is_refused() {
        let cert = cert_valid(2090, 2091);
        let err = verify_at(&cert, NOW).unwrap_err();
        assert!(
            matches!(
                err,
                rustls::Error::InvalidCertificate(
                    rustls::CertificateError::NotValidYetContext { .. }
                )
            ),
            "{err:?}"
        );
    }
}
