//! SEND-RS: ask the server to forward instances to another destination.

use crate::backend::dicomweb::http::SendTraced as _;
use log::{debug, error, info};

use super::DicomwebBackend;
use crate::backend::{BackendError, SendRsCapable, SendRsResult, SendRsScope, parse_send_result};

fn send_rs_url(base: &str, scope: &SendRsScope<'_>, tx_uid: &str) -> String {
    match scope {
        SendRsScope::Studies => format!("{base}/studies/send-requests/{tx_uid}"),
        SendRsScope::Series { study_uid } => {
            format!("{base}/studies/{study_uid}/series/send-requests/{tx_uid}")
        }
        SendRsScope::Instances {
            study_uid,
            series_uid,
        } => format!(
            "{base}/studies/{study_uid}/series/{series_uid}/instances/send-requests/{tx_uid}"
        ),
    }
}

impl SendRsCapable for DicomwebBackend {
    fn post_send_request(
        &self,
        scope: SendRsScope<'_>,
        tx_uid: &str,
        destination_url: &str,
        extra_params: &[(String, String)],
    ) -> Result<SendRsResult, BackendError> {
        let url_str = send_rs_url(&self.base_url, &scope, tx_uid);
        let mut req_url = reqwest::Url::parse(&url_str)
            .map_err(|e| BackendError(format!("Invalid SEND-RS URL {url_str}: {e}")))?;
        {
            let mut q = req_url.query_pairs_mut();
            q.append_pair("destination", destination_url);
            for (k, v) in extra_params {
                q.append_pair(k, v);
            }
        }
        debug!("SEND-RS POST {req_url}");

        let resp = self
            .client
            .post(req_url.clone())
            .header("Accept", "application/dicom+json")
            .header("Content-Length", "0")
            .send_traced("SEND-RS")
            .map_err(|e| BackendError(format!("SEND-RS POST failed for {url_str}: {e}")))?;

        let http_status = resp.status().as_u16();
        match http_status {
            202 => {
                let retry_after = resp
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let body = resp
                    .json::<serde_json::Value>()
                    .unwrap_or(serde_json::Value::Null);
                let mut result = parse_send_result(&body, http_status);
                result.retry_after = retry_after;
                info!("SEND-RS POST accepted: tx={tx_uid}");
                Ok(result)
            }
            409 => Err(BackendError(
                "SEND-RS: duplicate transaction UID — retry with a new UID".to_owned(),
            )),
            _ => {
                let body = resp.text().unwrap_or_default();
                error!("SEND-RS POST HTTP {http_status} for {url_str}: {body}");
                Err(BackendError(format!(
                    "SEND-RS POST failed: HTTP {http_status} {body}"
                )))
            }
        }
    }

    fn get_send_result(
        &self,
        scope: SendRsScope<'_>,
        tx_uid: &str,
    ) -> Result<SendRsResult, BackendError> {
        let url_str = send_rs_url(&self.base_url, &scope, tx_uid);
        debug!("SEND-RS GET {url_str}");

        let resp = self
            .client
            .get(&url_str)
            .header("Accept", "application/dicom+json")
            .send_traced("SEND-RS status")
            .map_err(|e| BackendError(format!("SEND-RS GET failed for {url_str}: {e}")))?;

        let http_status = resp.status().as_u16();
        match http_status {
            200 | 202 => {
                let retry_after = resp
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let body = resp
                    .json::<serde_json::Value>()
                    .unwrap_or(serde_json::Value::Null);
                let mut result = parse_send_result(&body, http_status);
                result.retry_after = retry_after;
                Ok(result)
            }
            404 => Err(BackendError(format!(
                "SEND-RS: transaction not found: {tx_uid}"
            ))),
            410 => Err(BackendError(format!(
                "SEND-RS: transaction expired (410 Gone): {tx_uid}"
            ))),
            _ => {
                let body = resp.text().unwrap_or_default();
                error!("SEND-RS GET HTTP {http_status} for {url_str}: {body}");
                Err(BackendError(format!(
                    "SEND-RS GET failed: HTTP {http_status} {body}"
                )))
            }
        }
    }
}
