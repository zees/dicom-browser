//! The server side of TLS, for the transient C-MOVE SCP (plan-70 §3, step 5).
//!
//! The SCP presents the connection's own certificate: a site normally issues
//! one certificate for both roles. It verifies the archive's certificate the
//! way the client side verifies a server's: a pinned certificate (in
//! `trusted_certs.pem`) replaces the chain check but not the validity period,
//! and anything else must chain to the system roots or to a pinned CA.

use std::collections::HashSet;
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    DigitallySignedStruct, DistinguishedName, RootCertStore, ServerConfig, SignatureScheme,
};

use super::identity::ClientIdentity;
use super::store::{cert_fingerprint, load_custom_certs};
use super::verifier::{check_validity_period, default_crypto_provider};

/// A server configuration presenting `identity`. With `require_client_cert`
/// a peer without an acceptable certificate is refused in the handshake
/// (ATNA mode); without it a certificate is asked for and verified when one
/// is sent, but not required.
pub fn build_rustls_server_config(
    identity: ClientIdentity,
    require_client_cert: bool,
) -> Result<Arc<ServerConfig>, String> {
    let system = rustls_native_certs::load_native_certs().certs;
    let pinned = load_custom_certs().unwrap_or_default();
    server_config_with(identity, require_client_cert, system, &pinned)
}

/// [`build_rustls_server_config`] with the trust anchors given: `system`
/// stands for the system store, `pinned` for `trusted_certs.pem`.
pub(crate) fn server_config_with(
    identity: ClientIdentity,
    require_client_cert: bool,
    system: Vec<CertificateDer<'static>>,
    pinned: &[CertificateDer<'static>],
) -> Result<Arc<ServerConfig>, String> {
    let provider = Arc::new(default_crypto_provider());
    let mut roots = RootCertStore::empty();
    for cert in system {
        let _ = roots.add(cert);
    }
    // A pinned CA certificate is a trust anchor for client certificates too.
    for cert in pinned {
        let _ = roots.add(cert.clone());
    }
    let inner = if roots.is_empty() {
        if require_client_cert {
            return Err(
                "no certificate to verify a peer's client certificate against: \
                 neither the system store nor the trusted certificates hold any"
                    .to_owned(),
            );
        }
        WebPkiClientVerifier::no_client_auth()
    } else {
        let builder =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone());
        let builder = if require_client_cert {
            builder
        } else {
            builder.allow_unauthenticated()
        };
        builder
            .build()
            .map_err(|e| format!("client certificate verifier: {e}"))?
    };
    let verifier = Arc::new(PinnedThenWebPkiClientVerifier {
        pinned: pinned.iter().map(cert_fingerprint).collect(),
        inner,
    });

    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls protocol versions: {e}"))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(identity.cert_chain, identity.key)
        .map_err(|e| format!("Use the certificate as a server certificate: {e}"))?;
    Ok(Arc::new(config))
}

#[derive(Debug)]
struct PinnedThenWebPkiClientVerifier {
    pinned: HashSet<[u8; 32]>,
    inner: Arc<dyn ClientCertVerifier>,
}

impl ClientCertVerifier for PinnedThenWebPkiClientVerifier {
    fn offer_client_auth(&self) -> bool {
        self.inner.offer_client_auth()
    }

    fn client_auth_mandatory(&self) -> bool {
        self.inner.client_auth_mandatory()
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.inner.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        // As on the client side (decision 10): a pin replaces the chain
        // check, not the validity period.
        for cert in std::iter::once(end_entity).chain(intermediates.iter()) {
            if self.pinned.contains(&cert_fingerprint(cert)) {
                check_validity_period(end_entity, now)?;
                check_validity_period(cert, now)?;
                return Ok(ClientCertVerified::assertion());
            }
        }
        self.inner
            .verify_client_cert(end_entity, intermediates, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}
