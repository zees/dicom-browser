//! STOW-RS store with transport-level retries.

use crate::backend::dicomweb::http::SendTraced as _;
use std::time::{Duration, Instant};

use dicom_object::DefaultDicomObject;
use log::{debug, error, info, warn};
use reqwest::blocking::Client;

use super::http::{
    build_http_client, https_mismatch_hint, is_transient_request_error, reqwest_error_chain,
};
use super::{DicomwebBackend, json_instance};
use crate::backend::BackendError;

/// Backoff before re-POSTing a STOW-RS request that failed at the transport
/// level. Deliberately short: the usual cause is a receiver that stalled under
/// the parallel store load and recovers within a second or two.
const STOW_RETRY_DELAYS_MS: &[u64] = &[500, 2_000];

/// A STOW-RS request body, built once per instance and re-sent unchanged by
/// every retry (`Bytes` clones share the buffer).
pub(super) struct StowPayload {
    content_type: String,
    body: bytes::Bytes,
}

impl StowPayload {
    /// One Part-10 part.
    pub(super) fn part10(file_bytes: Vec<u8>) -> Self {
        let boundary = format!("dicom_{}", uuid::Uuid::new_v4().simple());
        let mut body: Vec<u8> = Vec::with_capacity(file_bytes.len() + 128);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/dicom\r\n\r\n");
        body.extend_from_slice(&file_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        Self {
            content_type: format!(
                "multipart/related; type=\"application/dicom\"; boundary=\"{boundary}\""
            ),
            body: body.into(),
        }
    }

    /// DICOM JSON metadata plus bulk-data parts (plan-49).
    pub(super) fn json(obj: &DefaultDicomObject) -> Result<Self, BackendError> {
        let encoded = json_instance::encode_stow_json(obj)
            .map_err(|e| BackendError(format!("STOW-RS (DICOM JSON): {e}")))?;
        Ok(Self {
            content_type: encoded.content_type,
            body: encoded.body.into(),
        })
    }
}

/// Outcome of one STOW-RS POST attempt.
enum StowError {
    /// No response, but the attempt ended quickly — connection refused, reset,
    /// or closed in flight. Cheap to repeat, so it follows the full ladder.
    Retryable(String),
    /// The entire budget elapsed with no response. Observed cause is a receiver
    /// that has fallen behind the push: the same instance a bulk transfer
    /// cannot land is accepted immediately when sent on its own afterwards.
    /// So the retry is worth making, but only after [`STOW_DRAIN_BACKOFF`] —
    /// long enough for the receiver's backlog to clear — and on a connection
    /// this exchange has not already been stuck on.
    TimedOut(String),
    Fatal(String),
}

/// Pause before re-POSTing after a full-budget timeout, sized to let a
/// receiver's ingest backlog drain. The sub-second entries in
/// [`STOW_RETRY_DELAYS_MS`] are useless here — a queue that takes a minute to
/// clear is in exactly the same state 500 ms later.
const STOW_DRAIN_BACKOFF: Duration = Duration::from_secs(60);

/// Budget for one STOW-RS POST, overriding the client-wide default.
///
/// Deliberately flat rather than scaled by payload. Measured throughput to a
/// healthy receiver runs 8–88 MB/s, so even a 113 MB instance needs well under
/// a minute of wire time; what the budget actually has to survive is
/// receiver-side queueing, which is size-independent — a 20 KB instance has
/// been observed waiting 63 s alongside 100 MB ones and completing normally.
/// Scaling by size only inflates the worst case for objects a receiver never
/// answers on.
const STOW_TIMEOUT: Duration = Duration::from_secs(120);

/// How many attempts may end in a full-budget timeout before giving up.
const MAX_TIMEOUT_ATTEMPTS: usize = 2;

impl DicomwebBackend {
    /// Store one instance via STOW-RS.
    ///
    /// Each attempt is admitted through [`StoreGate`], so an instance large
    /// enough to hold the bottleneck queue full runs with nothing else on the
    /// wire. Transport-level failures are re-POSTed along
    /// [`STOW_RETRY_DELAYS_MS`]; re-POSTing is safe, since a receiver that did
    /// ingest the instance before going quiet sees the retry as an ordinary
    /// duplicate store of the same SOP Instance UID, not a new one.
    pub(super) fn stow_rs(&self, payload: StowPayload) -> Result<(), BackendError> {
        let url = self.endpoint("studies");
        let mut last_err = String::new();
        let mut timeouts = 0usize;
        // Set after a timeout so the next attempt runs on its own client, and
        // therefore its own connection pool: whatever the previous exchange was
        // stuck on — a backed-up receiver or a connection it had given up
        // reading — the retry does not inherit it.
        let mut fresh_client: Option<Client> = None;
        for (attempt, &wait_ms) in std::iter::once(&0u64)
            .chain(STOW_RETRY_DELAYS_MS.iter())
            .enumerate()
        {
            if attempt > 0 {
                let wait = if fresh_client.is_some() {
                    STOW_DRAIN_BACKOFF
                } else {
                    Duration::from_millis(wait_ms)
                };
                warn!(
                    "STOW-RS retry {attempt} for {url} in {} s{} after: {last_err}",
                    wait.as_secs_f32(),
                    if fresh_client.is_some() {
                        " on a fresh connection"
                    } else {
                        ""
                    }
                );
                std::thread::sleep(wait);
            }
            let client = fresh_client.as_ref().unwrap_or(&self.client);
            // Held for this attempt only: a large upload takes the wire
            // exclusively, but must not keep holding it across a drain backoff.
            let _pass = self.store_gate.admit(payload.body.len());
            match self.stow_rs_attempt(client, &url, &payload) {
                Ok(()) => return Ok(()),
                Err(StowError::Retryable(detail)) => last_err = detail,
                Err(StowError::TimedOut(detail)) => {
                    last_err = detail;
                    timeouts += 1;
                    if timeouts >= MAX_TIMEOUT_ATTEMPTS {
                        break;
                    }
                    fresh_client = Some(build_http_client(STOW_TIMEOUT, &self.auth));
                }
                Err(StowError::Fatal(detail)) => {
                    error!("STOW-RS failed for {url}: {detail}");
                    return Err(BackendError(format!("STOW-RS failed for {url}: {detail}")));
                }
            }
        }
        error!(
            "STOW-RS request failed for {url} after {} attempts: {last_err}",
            STOW_RETRY_DELAYS_MS.len() + 1
        );
        Err(BackendError(format!(
            "STOW-RS request failed for {url}: {last_err}"
        )))
    }

    /// One STOW-RS POST. `RequestBuilder::body` consumes its body, so each
    /// attempt sends a cheap clone of the prepared payload.
    fn stow_rs_attempt(
        &self,
        client: &Client,
        url: &str,
        payload: &StowPayload,
    ) -> Result<(), StowError> {
        let body = payload.body.clone();
        debug!(
            "STOW-RS POST {} ({} bytes payload, {} s timeout)",
            url,
            body.len(),
            STOW_TIMEOUT.as_secs()
        );
        // Wall time across `send()` is the only local measure of what the
        // upload actually achieved: reqwest arms the request deadline and
        // begins writing the body in the same future, so elapsed-vs-timeout
        // separates "we never got the bytes out" from "the receiver answered
        // slowly", without needing a packet capture on either end.
        let payload_len = body.len();
        let started = Instant::now();
        let resp = client
            .post(url)
            .header("Content-Type", payload.content_type.as_str())
            .timeout(STOW_TIMEOUT)
            .body(body)
            .send_traced("STOW-RS")
            .map_err(|e| {
                // Log the whole source chain — reqwest's own Display stops at
                // "error sending request for url (…)" and drops the reason
                // (operation timed out, connection refused, …).
                let detail = format!(
                    "{}{} (after {:.1} s of a {} s budget, {} bytes payload)",
                    reqwest_error_chain(&e),
                    https_mismatch_hint(url, &e),
                    started.elapsed().as_secs_f64(),
                    STOW_TIMEOUT.as_secs(),
                    payload_len
                );
                if e.is_timeout() {
                    StowError::TimedOut(detail)
                } else if is_transient_request_error(&e) {
                    StowError::Retryable(detail)
                } else {
                    StowError::Fatal(detail)
                }
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = resp.text().unwrap_or_default();
            let hint = if status == reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE {
                self.encoding_hint()
            } else {
                String::new()
            };
            return Err(StowError::Fatal(format!("HTTP {status} {body_text}{hint}")));
        }
        let elapsed = started.elapsed();
        info!(
            "STOW-RS complete: HTTP {} for {url} ({} bytes in {:.2} s, {:.1} MB/s)",
            resp.status().as_u16(),
            payload_len,
            elapsed.as_secs_f64(),
            payload_len as f64 / elapsed.as_secs_f64().max(0.001) / 1_048_576.0
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_TIMEOUT_ATTEMPTS, STOW_DRAIN_BACKOFF, STOW_RETRY_DELAYS_MS, STOW_TIMEOUT};

    /// A receiver that never answers must not hold a store worker open-endedly:
    /// the worst case is the capped number of full-budget attempts plus the
    /// drain backoff between them.
    #[test]
    fn unresponsive_receiver_is_bounded() {
        // N full-budget attempts are separated by N-1 drain backoffs.
        let worst_case = STOW_TIMEOUT.as_secs() * MAX_TIMEOUT_ATTEMPTS as u64
            + STOW_DRAIN_BACKOFF.as_secs() * (MAX_TIMEOUT_ATTEMPTS as u64 - 1);
        assert_eq!(worst_case, 300);
    }

    /// The drain backoff has to outlast the receiver stalls actually measured
    /// (~63 s of queueing), or the retry just meets the same backlog.
    #[test]
    fn drain_backoff_outlasts_the_short_ladder() {
        let short_ladder: u64 = STOW_RETRY_DELAYS_MS.iter().sum();
        assert!(STOW_DRAIN_BACKOFF.as_millis() as u64 > short_ladder * 10);
    }
}
