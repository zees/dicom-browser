use crate::backend::tls;
use crate::config::{DicomWebConfig, FhirConfig};
use log::{error, warn};
use reqwest::blocking::Client;
use reqwest::redirect;
use std::time::Duration;

/// Per-connection HTTP credentials.
///
/// The bearer token and the mutual-TLS client identity are bundled because they
/// always travel together: every helper that builds a client for a connection
/// needs both, and a server demanding one commonly demands the other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpAuth {
    /// Sent as `Authorization: Bearer <token>` on every request.
    pub jwt_token: Option<String>,
    /// Path to a PEM client certificate chain (leaf first), presented when the
    /// server sends a TLS CertificateRequest.
    pub client_cert: Option<String>,
    /// Path to the PEM private key for `client_cert`. `None` means the key is
    /// in the certificate file (combined PEM).
    pub client_key: Option<String>,
}

impl HttpAuth {
    pub fn token(&self) -> Option<&str> {
        self.jwt_token.as_deref().filter(|t| !t.is_empty())
    }

    /// Load the configured client identity. `None` when no certificate is
    /// configured, `Some(Err(_))` when one is configured but unusable.
    fn identity(&self) -> Option<Result<tls::ClientIdentity, String>> {
        let cert = self
            .client_cert
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let key = self
            .client_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Some(tls::load_client_identity(cert, key))
    }
}

impl From<&DicomWebConfig> for HttpAuth {
    fn from(c: &DicomWebConfig) -> Self {
        Self {
            jwt_token: c.jwt_token.clone(),
            client_cert: c.tls_client_cert.clone(),
            client_key: c.tls_client_key.clone(),
        }
    }
}

impl From<&FhirConfig> for HttpAuth {
    fn from(c: &FhirConfig) -> Self {
        Self {
            jwt_token: c.jwt_token.clone(),
            client_cert: c.tls_client_cert.clone(),
            client_key: c.tls_client_key.clone(),
        }
    }
}

pub(crate) fn build_http_client(timeout: Duration, auth: &HttpAuth) -> Client {
    let mut builder = Client::builder().timeout(timeout);

    if let Some(token) = auth.token() {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(reqwest::header::AUTHORIZATION, value);
        }
        builder = builder.default_headers(headers);
    }

    // A misconfigured certificate is not fatal here: the request that follows
    // fails with the server's TLS alert, and the connection-settings dialog
    // validates the path as it is typed. Log loudly so the cause is findable.
    let identity = match auth.identity() {
        Some(Ok(id)) => Some(id),
        Some(Err(e)) => {
            error!("HTTP client: client certificate unusable, continuing without it: {e}");
            None
        }
        None => None,
    };
    let has_identity = identity.is_some();

    // Use a rustls ClientConfig that pins user-trusted certificates by
    // SHA-256 fingerprint and falls back to the system root store for
    // everything else. See `tls::build_rustls_client_config_owned`.
    match tls::build_rustls_client_config_owned(identity) {
        Ok(tls_config) => {
            builder = builder.use_preconfigured_tls(tls_config);
        }
        Err(e) => {
            warn!("HTTP client: failed to build pinned rustls config: {e}");
        }
    }

    if has_identity {
        builder = builder.redirect(same_host_redirect_policy());
    }

    match builder.build() {
        Ok(client) => client,
        Err(e) => {
            error!("HTTP client build failed, falling back to defaults: {e:?}");
            Client::builder()
                .timeout(timeout)
                .build()
                .unwrap_or_else(|_| Client::new())
        }
    }
}

/// Redirect policy for clients that carry a client certificate.
///
/// A DIMSE association only ever reaches the host you named, but an HTTP client
/// follows redirects — and would present the certificate (and the bearer token)
/// to whatever host the redirect names. Same-host redirects are still followed;
/// a cross-host one stops, handing the 3xx back to the caller instead.
fn same_host_redirect_policy() -> redirect::Policy {
    redirect::Policy::custom(|attempt| {
        let same_host = redirect_stays_on_host(attempt.previous().last(), attempt.url());
        let depth = attempt.previous().len();

        if !same_host {
            attempt.stop()
        } else if depth > 10 {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    })
}

/// Whether a redirect to `next` stays on the host of the request it came from.
/// Split out of the policy closure because reqwest's `Attempt` cannot be
/// constructed outside its own crate, so this is the only testable seam.
fn redirect_stays_on_host(previous: Option<&reqwest::Url>, next: &reqwest::Url) -> bool {
    previous
        .and_then(|u| u.host_str())
        .zip(next.host_str())
        .is_some_and(|(prev, next)| prev.eq_ignore_ascii_case(next))
}

pub(crate) fn reqwest_error_chain(e: &reqwest::Error) -> String {
    use std::error::Error as StdError;
    let mut msg = format!("{e}");
    let mut source: Option<&dyn StdError> = e.source();
    while let Some(s) = source {
        msg.push_str(&format!(" -> {s}"));
        source = s.source();
    }
    msg
}

/// True when a request failed before any response was received: a connect
/// failure, a receiver that stalled past the client timeout, or a connection
/// dropped in flight. Those are worth re-sending; a status, redirect or decode
/// error means the server did answer and a retry would only repeat it.
pub(crate) fn is_transient_request_error(e: &reqwest::Error) -> bool {
    e.is_timeout() || e.is_connect() || e.is_request()
}

pub(crate) fn https_mismatch_hint(url: &str, e: &reqwest::Error) -> &'static str {
    let is_http = url.trim_start().to_ascii_lowercase().starts_with("http://");
    let is_transport_error =
        !e.is_status() && !e.is_timeout() && !e.is_redirect() && !e.is_decode();
    if is_http && is_transport_error {
        " — server may require HTTPS (try changing http:// to https://)"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_credentials_are_treated_as_absent() {
        let auth = HttpAuth {
            jwt_token: Some(String::new()),
            client_cert: Some("   ".to_owned()),
            client_key: Some(String::new()),
        };
        assert_eq!(auth.token(), None);
        assert!(
            auth.identity().is_none(),
            "a blank path must not count as a configured certificate"
        );
    }

    #[test]
    fn no_certificate_configured_yields_no_identity() {
        let token_only = HttpAuth {
            jwt_token: Some("abc".to_owned()),
            ..HttpAuth::default()
        };
        assert!(token_only.identity().is_none());
        assert!(HttpAuth::default().identity().is_none());
    }

    #[test]
    fn unreadable_certificate_surfaces_as_an_error() {
        let auth = HttpAuth {
            client_cert: Some("/nonexistent/client.pem".to_owned()),
            ..HttpAuth::default()
        };
        assert!(matches!(auth.identity(), Some(Err(_))));
    }

    #[test]
    fn config_credentials_carry_over_to_http_auth() {
        let mut cfg = DicomWebConfig::new("https://example.org/dicom-web");
        cfg.jwt_token = Some("tok".to_owned());
        cfg.tls_client_cert = Some("/pki/client.pem".to_owned());
        cfg.tls_client_key = Some("/pki/client-key.pem".to_owned());
        let auth = HttpAuth::from(&cfg);
        assert_eq!(auth.token(), Some("tok"));
        assert_eq!(auth.client_cert.as_deref(), Some("/pki/client.pem"));
        assert_eq!(auth.client_key.as_deref(), Some("/pki/client-key.pem"));

        let mut fhir = FhirConfig::new("https://example.org/fhir");
        fhir.tls_client_cert = Some("/pki/client.pem".to_owned());
        let fhir_auth = HttpAuth::from(&fhir);
        assert_eq!(fhir_auth.client_cert.as_deref(), Some("/pki/client.pem"));
        assert_eq!(fhir_auth.token(), None);
    }

    /// A client carrying a certificate must not offer it to a host the original
    /// request never named.
    #[test]
    fn redirects_stay_on_host() {
        let url = |s: &str| s.parse::<reqwest::Url>().unwrap();

        let from = url("https://pacs.example.org/studies/1");
        assert!(redirect_stays_on_host(
            Some(&from),
            &url("https://pacs.example.org/studies/2")
        ));
        // Same host, different port or scheme is still the same host.
        assert!(redirect_stays_on_host(
            Some(&from),
            &url("https://pacs.example.org:8443/studies")
        ));
        // Host comparison is case-insensitive, as DNS is.
        assert!(redirect_stays_on_host(
            Some(&from),
            &url("https://PACS.example.org/studies")
        ));

        assert!(!redirect_stays_on_host(
            Some(&from),
            &url("https://elsewhere.example.net/studies")
        ));
        // A subdomain is a different host.
        assert!(!redirect_stays_on_host(
            Some(&from),
            &url("https://evil.pacs.example.org/studies")
        ));
        // No previous request means nothing to compare against — refuse.
        assert!(!redirect_stays_on_host(
            None,
            &url("https://pacs.example.org/studies")
        ));
    }
}
