use crate::backend::{InstanceTransfer, TRANSFER_ABORTED, tls};
use crate::config::{DicomWebConfig, FhirConfig};
use log::{debug, error, warn};
use reqwest::blocking::Client;
use reqwest::redirect;
use std::time::{Duration, Instant};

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
    // ATNA mode's backstop (plan-70 §3): no plain-http request, whichever
    // path built the client and wherever a redirect points. The readable
    // refusal comes earlier, from `atna_gate::refusal`.
    let mut builder = Client::builder()
        .timeout(timeout)
        .https_only(crate::audit::is_enabled());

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
                .https_only(crate::audit::is_enabled())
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

/// `send` for every DICOMweb and FHIR request, which makes it the one place
/// that:
///
/// - opens the `http.request` span (plan-86 §3.4). `route` names the
///   service and resource ("QIDO-RS", "WADO-RS instance"), never the
///   expanded URL: span fields carry no UIDs (plan-86 decision 9);
/// - records a certificate failure as a Node Authentication alert
///   (plan-70 §5).
pub(crate) trait SendTraced {
    fn send_traced(self, route: &'static str) -> reqwest::Result<reqwest::blocking::Response>;
}

impl SendTraced for reqwest::blocking::RequestBuilder {
    fn send_traced(self, route: &'static str) -> reqwest::Result<reqwest::blocking::Response> {
        let (client, request) = self.build_split();
        let request = request?;
        let peer = peer_of(request.url());
        let span = tracing::info_span!(
            "http.request",
            method = %request.method(),
            route,
            peer = %peer,
            status = tracing::field::Empty,
        );
        let _entered = span.enter();
        match client.execute(request) {
            Ok(resp) => {
                span.record("status", resp.status().as_u16());
                Ok(resp)
            }
            Err(e) => {
                tls::audit_node_authentication_failure(&peer, "HTTPS request", &error_chain(&e));
                Err(e)
            }
        }
    }
}

/// `host:port` of a request URL, the port defaulted by scheme.
fn peer_of(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port_or_known_default() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

pub(crate) fn reqwest_error_chain(e: &reqwest::Error) -> String {
    error_chain(e)
}

/// `e` followed by each of its sources, `" -> "`-separated. reqwest's own
/// message is often only the category ("error decoding response body") with
/// the cause ("operation timed out") one level down.
pub(crate) fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = format!("{e}");
    let mut source = e.source();
    while let Some(s) = source {
        msg.push_str(&format!(" -> {s}"));
        source = s.source();
    }
    msg
}

/// A response body read in chunks, with the client timeout acting as a
/// *stall* limit rather than a limit on the whole transfer.
///
/// The blocking client gives every wait its own fresh deadline: `bytes()` is
/// one wait, so the entire body must arrive within the timeout, which a
/// ~100 MB dose over an intercontinental link cannot. Each `Read::read` is its
/// own wait too, so reading in chunks lets a transfer run as long as data keeps
/// flowing and still fails when the server goes quiet for a full timeout.
/// Only valid for requests without a per-request `.timeout()`: that one is a
/// total deadline enforced underneath, on the whole body.
///
/// `transfer`, when given, is fed the announced size and every chunk, and a
/// transfer it wants aborted fails the next read. A body still arriving after
/// [`SLOW_BODY_LOG_INTERVAL`] is logged at that interval, named by `label`, so
/// a long download is visible in the log too.
pub(crate) struct MeteredBody<'a> {
    resp: reqwest::blocking::Response,
    label: &'a str,
    transfer: Option<&'a InstanceTransfer<'a>>,
    announced: Option<u64>,
    received: u64,
    started: Instant,
    next_log: Duration,
}

impl<'a> MeteredBody<'a> {
    pub(crate) fn new(
        resp: reqwest::blocking::Response,
        label: &'a str,
        transfer: Option<&'a InstanceTransfer<'a>>,
    ) -> Self {
        let announced = resp.content_length();
        if let (Some(t), Some(n)) = (transfer, announced) {
            t.expect(n);
        }
        Self {
            resp,
            label,
            transfer,
            announced,
            received: 0,
            started: Instant::now(),
            next_log: SLOW_BODY_LOG_INTERVAL,
        }
    }

    /// Content-Length, when the server sent one.
    pub(crate) fn announced(&self) -> Option<u64> {
        self.announced
    }

    /// A size learnt from the body itself (a multipart part's own
    /// Content-Length inside a chunked response), used when the response
    /// announced none.
    pub(crate) fn announce(&mut self, n: u64) {
        if self.announced.is_none() {
            self.announced = Some(n);
            if let Some(t) = self.transfer {
                t.expect(n);
            }
        }
    }

    /// Bytes read so far.
    pub(crate) fn received(&self) -> u64 {
        self.received
    }
}

impl std::io::Read for MeteredBody<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.transfer.is_some_and(InstanceTransfer::should_abort) {
            return Err(std::io::Error::other(TRANSFER_ABORTED));
        }
        let n = self.resp.read(buf)?;
        self.received += n as u64;
        if let Some(t) = self.transfer {
            t.received(n as u64);
        }
        if n > 0 && self.started.elapsed() >= self.next_log {
            self.next_log += SLOW_BODY_LOG_INTERVAL;
            let total = self
                .announced
                .map_or_else(String::new, |n| format!(" of {}", mb(n)));
            debug!(
                "{}: {}{total} received after {:.0} s",
                self.label,
                mb(self.received),
                self.started.elapsed().as_secs_f64()
            );
        }
        Ok(n)
    }
}

/// Read a whole response body through a [`MeteredBody`].
pub(crate) fn read_body_streaming(
    resp: reqwest::blocking::Response,
    label: &str,
    transfer: Option<&InstanceTransfer>,
) -> std::io::Result<bytes::Bytes> {
    use std::io::Read;
    let mut body = MeteredBody::new(resp, label, transfer);
    // Capped so a bogus Content-Length cannot reserve gigabytes up front.
    let hint = body
        .announced()
        .map_or(0, |n| n.min(256 * 1024 * 1024) as usize);
    let mut buf = Vec::with_capacity(hint);
    body.read_to_end(&mut buf)?;
    Ok(bytes::Bytes::from(buf))
}

/// How often [`read_body_streaming`] logs a body that is still arriving.
const SLOW_BODY_LOG_INTERVAL: Duration = Duration::from_secs(10);

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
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

    /// Serve one HTTP response on a local port: headers at once, then `chunks`
    /// body pieces of 1 KB each `gap` apart, then `stall` of silence before
    /// closing. With a non-zero `stall`, Content-Length claims one chunk more
    /// than is sent, so the stall falls mid-body.
    fn trickle_server(chunks: usize, gap: Duration, stall: Duration) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 4096];
            let _ = sock.read(&mut req);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/dicom\r\nContent-Length: {}\r\n\r\n",
                (chunks + usize::from(!stall.is_zero())) * 1024
            );
            sock.write_all(head.as_bytes()).unwrap();
            for _ in 0..chunks {
                std::thread::sleep(gap);
                if sock.write_all(&[7u8; 1024]).is_err() {
                    return;
                }
            }
            std::thread::sleep(stall);
        });
        format!("http://{addr}/")
    }

    /// A body that takes several timeouts in total to arrive, but never goes
    /// quiet for one, must be read in full.
    #[test]
    fn slow_body_outlasting_timeout_is_read_in_full() {
        let url = trickle_server(8, Duration::from_millis(100), Duration::ZERO);
        let client = build_http_client(Duration::from_millis(300), &HttpAuth::default());
        let resp = client.get(url).send().unwrap();
        let meter = crate::backend::TransferMeter::new(1, |_| {});
        let transfer = meter.start();
        let body = read_body_streaming(resp, "test", Some(&transfer))
            .expect("trickled body must not time out");
        assert_eq!(body.len(), 8 * 1024);
        let s = meter.snapshot();
        assert_eq!(s.bytes, 8 * 1024, "every chunk must reach the meter");
        assert!(
            (s.fraction - 1.0).abs() < 1e-6,
            "announced size fully received"
        );
    }

    /// A server that stops sending mid-body still fails, and the error chain
    /// names the timeout rather than stopping at "error decoding response body".
    #[test]
    fn stalled_body_times_out_with_cause_in_chain() {
        let url = trickle_server(1, Duration::ZERO, Duration::from_secs(3));
        let client = build_http_client(Duration::from_millis(300), &HttpAuth::default());
        let resp = client.get(url).send().unwrap();
        let err = read_body_streaming(resp, "test", None).expect_err("stalled body must time out");
        let chain = error_chain(&err);
        assert!(
            chain.contains("timed out"),
            "chain lacks the cause: {chain}"
        );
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
