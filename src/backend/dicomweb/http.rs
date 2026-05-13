use std::time::Duration;
use reqwest::blocking::Client;
use log::{debug, error, warn};
use crate::backend::tls;

pub(crate) fn build_http_client(timeout: Duration, jwt_token: Option<&str>) -> Client {
    let mut builder = Client::builder().timeout(timeout);

    if let Some(token) = jwt_token.filter(|t| !t.is_empty()) {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(reqwest::header::AUTHORIZATION, value);
        }
        builder = builder.default_headers(headers);
    }

    match tls::load_reqwest_root_certificates() {
        Ok(extra_roots) => {
            let count = extra_roots.len();
            if count > 0 {
                builder = builder.tls_certs_merge(extra_roots);
                debug!("DICOMweb HTTP client: loaded {count} local TLS cert(s)");
            }
        }
        Err(e) => {
            warn!("DICOMweb HTTP client: failed to load local TLS certs: {e}");
        }
    }

    match builder.build() {
        Ok(client) => client,
        Err(e) => {
            error!("DICOMweb HTTP client build failed, falling back to defaults: {e:?}");
            Client::builder().timeout(timeout).build().unwrap_or_else(|_| Client::new())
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

pub(crate) fn https_mismatch_hint(url: &str, e: &reqwest::Error) -> &'static str {
    let is_http = url.trim_start().to_ascii_lowercase().starts_with("http://");
    let is_transport_error = !e.is_status() && !e.is_timeout() && !e.is_redirect() && !e.is_decode();
    if is_http && is_transport_error {
        " — server may require HTTPS (try changing http:// to https://)"
    } else {
        ""
    }
}
