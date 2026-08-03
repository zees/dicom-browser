use crate::backend::tls;
use log::{error, warn};
use reqwest::blocking::Client;
use std::time::Duration;

pub(crate) fn build_http_client(timeout: Duration, jwt_token: Option<&str>) -> Client {
    let mut builder = Client::builder().timeout(timeout);

    if let Some(token) = jwt_token.filter(|t| !t.is_empty()) {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(reqwest::header::AUTHORIZATION, value);
        }
        builder = builder.default_headers(headers);
    }

    // Use a rustls ClientConfig that pins user-trusted certificates by
    // SHA-256 fingerprint and falls back to the system root store for
    // everything else. See `tls::build_rustls_client_config_owned`.
    match tls::build_rustls_client_config_owned(None) {
        Ok(tls_config) => {
            builder = builder.use_preconfigured_tls(tls_config);
        }
        Err(e) => {
            warn!("HTTP client: failed to build pinned rustls config: {e}");
        }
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
