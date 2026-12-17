//! The query editor's QIDO-RS request (plan-83 phase 4): sent as built, every
//! answer object a response, the HTTP status the final one.
//!
//! An error status is a result the user asked to see, so it ends the query
//! with [`FindEvent::HttpDone`], never `Err`; `Err` is for a request that did
//! not get an HTTP answer at all.

use crate::backend::dicomweb::http::SendTraced as _;
use std::time::{Duration, Instant};

use log::{debug, info};
use serde_json::Value;

use super::DicomwebBackend;
use super::http::https_mismatch_hint;
use super::json_instance::query_answer_object;
use crate::backend::{BackendError, FindEvent, QueryCancel, RawFindRequest};
use crate::dicomhelper::qr_keys::{QidoOptions, QrLevel, qido_query};

/// How much of an error body the result shows.
const MESSAGE_LIMIT: usize = 2000;

impl DicomwebBackend {
    pub(super) fn raw_find_impl(
        &self,
        req: &RawFindRequest,
        cancel: &QueryCancel,
        on_event: &mut dyn FnMut(FindEvent),
    ) -> Result<(), BackendError> {
        let started = Instant::now();
        let target = match &req.qido_target {
            Some(t) => t.clone(),
            None => match qido_query(
                req.model,
                QrLevel::Study,
                &req.identifier,
                &QidoOptions::default(),
            ) {
                Ok(q) => q.target(),
                Err(reason) => {
                    on_event(FindEvent::Rejected {
                        reason,
                        elapsed: started.elapsed(),
                    });
                    return Ok(());
                }
            },
        };
        let url = match self.target_url(&target) {
            Ok(u) => u,
            Err(reason) => {
                on_event(FindEvent::Rejected {
                    reason,
                    elapsed: started.elapsed(),
                });
                return Ok(());
            }
        };
        // The resource and parameter names only: the values hold PHI.
        info!(
            "raw QIDO-RS: GET {} params [{}]",
            url.path(),
            url.query_pairs()
                .map(|(k, _)| k.into_owned())
                .collect::<Vec<_>>()
                .join(", ")
        );
        debug!("raw QIDO-RS: GET {url}");
        if cancel.is_cancelled() {
            on_event(stopped(started.elapsed(), "before the request was sent"));
            return Ok(());
        }
        let request = format!("GET {url}");
        let sent = self
            .client
            .get(url.clone())
            .header("Accept", "application/dicom+json")
            .send_traced("QIDO-RS raw");
        crate::audit::query(
            crate::audit::Peer::http(&self.base_url),
            crate::audit::QueryRecord::Http {
                url: url.to_string(),
            },
            sent.as_ref().is_ok_and(|r| r.status().is_success()),
        );
        let resp = sent.map_err(|e| {
            BackendError(format!(
                "DICOMweb request failed: {e}{}",
                https_mismatch_hint(url.as_str(), &e)
            ))
        })?;
        let status = resp.status();
        let warnings: Vec<String> = resp
            .headers()
            .get_all(reqwest::header::WARNING)
            .iter()
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
            .collect();
        if cancel.is_cancelled() {
            on_event(stopped(started.elapsed(), "the answer was not read"));
            return Ok(());
        }
        let body = resp
            .bytes()
            .map_err(|e| BackendError(format!("DICOMweb answer could not be read: {e}")))?;
        let (responses, message) = answer_events(status.as_u16(), &body, started);
        info!(
            "raw QIDO-RS: HTTP {} with {} object(s) in {:.0} ms",
            status.as_u16(),
            responses.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        for r in responses {
            on_event(r);
        }
        on_event(FindEvent::HttpDone {
            status: status.as_u16(),
            request,
            warnings,
            message,
            elapsed: started.elapsed(),
        });
        Ok(())
    }

    /// The full URL of `target`: relative to the base URL, or the base URL's
    /// own form pasted whole. Any other absolute URL is refused, so the
    /// connection's credentials never go to another server.
    fn target_url(&self, target: &str) -> Result<reqwest::Url, String> {
        let target = target.trim();
        let relative = if let Some(rest) = target.strip_prefix(&self.base_url) {
            rest
        } else if target.starts_with("http://") || target.starts_with("https://") {
            return Err(format!(
                "The request has to go to this connection's base URL, {}",
                self.base_url
            ));
        } else {
            target
        };
        let url = self.endpoint(relative.trim_start_matches('/'));
        reqwest::Url::parse(&url).map_err(|e| format!("Not a valid URL ({e}): {url}"))
    }
}

fn stopped(elapsed: Duration, when: &str) -> FindEvent {
    FindEvent::Aborted {
        by_peer: false,
        reason: format!("Stopped {when}"),
        elapsed,
    }
}

/// The answer objects of a QIDO-RS body as responses, and what to say about
/// the body when it is not a list of them. 204 and an empty 200 are no
/// matches; an error status's body is shown, not parsed.
fn answer_events(status: u16, body: &[u8], started: Instant) -> (Vec<FindEvent>, String) {
    if !(200..300).contains(&status) {
        return (Vec::new(), excerpt(body));
    }
    if status == 204 || body.trim_ascii().is_empty() {
        return (Vec::new(), String::new());
    }
    let objects = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Array(objects)) => objects,
        Ok(_) => {
            return (
                Vec::new(),
                format!("The answer is JSON but not an array: {}", excerpt(body)),
            );
        }
        Err(e) => {
            return (
                Vec::new(),
                format!("The answer is not DICOM JSON ({e}): {}", excerpt(body)),
            );
        }
    };
    let events = objects
        .into_iter()
        .map(|ds| {
            let (identifier, decode_error) = match query_answer_object(ds) {
                Ok(obj) => (Some(obj), None),
                Err(e) => (None, Some(e)),
            };
            FindEvent::Response {
                status,
                identifier,
                decode_error,
                elapsed: started.elapsed(),
            }
        })
        .collect();
    (events, String::new())
}

fn excerpt(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    match text.char_indices().nth(MESSAGE_LIMIT) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::dicomweb::tests::unreachable_backend;
    use dicom_dictionary_std::tags;

    fn identifiers(events: &[FindEvent]) -> Vec<String> {
        events
            .iter()
            .map(|e| match e {
                FindEvent::Response {
                    identifier: Some(id),
                    ..
                } => id
                    .get(tags::STUDY_INSTANCE_UID)
                    .and_then(|e| e.to_str().ok())
                    .map(|s| s.into_owned())
                    .unwrap_or_default(),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn every_answer_object_is_a_response() {
        let body = br#"[
            {"0020000D":{"vr":"UI","Value":["1.2"]}},
            {"0020000D":{"vr":"UI","Value":["1.3"]},"00100010":{"vr":"PN"}}
        ]"#;
        let (events, message) = answer_events(200, body, Instant::now());
        assert_eq!(identifiers(&events), ["1.2", "1.3"]);
        assert!(message.is_empty());
    }

    #[test]
    fn no_content_and_an_empty_body_are_no_matches() {
        assert!(answer_events(204, b"", Instant::now()).0.is_empty());
        let (events, message) = answer_events(200, b"  ", Instant::now());
        assert!(events.is_empty() && message.is_empty());
    }

    #[test]
    fn an_error_status_keeps_its_body_and_a_bad_body_is_explained() {
        let (events, message) = answer_events(400, b"unknown attribute Foo", Instant::now());
        assert!(events.is_empty());
        assert_eq!(message, "unknown attribute Foo");
        let (events, message) = answer_events(200, b"<html>", Instant::now());
        assert!(events.is_empty());
        assert!(message.contains("not DICOM JSON"), "{message}");
        let (_, message) = answer_events(200, b"{}", Instant::now());
        assert!(message.contains("not an array"), "{message}");
    }

    #[test]
    fn an_object_that_does_not_decode_is_a_response_with_its_error() {
        let body = br#"[{"0020000D":{"vr":"UI","Value":[1]}}]"#;
        let (events, _) = answer_events(200, body, Instant::now());
        assert!(matches!(
            &events[..],
            [FindEvent::Response {
                identifier: None,
                decode_error: Some(_),
                ..
            }]
        ));
    }

    #[test]
    fn targets_stay_on_the_base_url() {
        let backend = unreachable_backend();
        let base = backend.base_url.clone();
        let url = backend.target_url("studies?PatientName=A*").unwrap();
        assert_eq!(url.as_str(), format!("{base}/studies?PatientName=A*"));
        let url = backend.target_url(&format!("{base}/series")).unwrap();
        assert_eq!(url.as_str(), format!("{base}/series"));
        assert!(
            backend
                .target_url("https://elsewhere.example/studies")
                .is_err()
        );
    }

    #[test]
    fn a_stop_before_sending_ends_without_a_request() {
        let backend = unreachable_backend();
        let cancel = QueryCancel::new();
        cancel.cancel();
        let mut events = Vec::new();
        let req = RawFindRequest::new(
            crate::dicomhelper::qr_keys::InfoModel::StudyRoot,
            dicom_object::InMemDicomObject::new_empty(),
        );
        backend
            .raw_find_impl(&req, &cancel, &mut |e| events.push(e))
            .unwrap();
        assert!(matches!(
            &events[..],
            [FindEvent::Aborted { by_peer: false, .. }]
        ));
    }

    /// Answer one request with `status`, a Warning header and `body`, and
    /// hand back the request line it got.
    fn one_shot_server(
        status: &str,
        body: &'static str,
    ) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let status = status.to_owned();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 4096];
            let n = sock.read(&mut req).unwrap_or(0);
            let text = String::from_utf8_lossy(&req[..n]).into_owned();
            let _ = tx.send(text.lines().next().unwrap_or_default().to_owned());
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/dicom+json\r\n\
                 Warning: 299 server \"The fuzzymatching parameter is not supported\"\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.write_all(body.as_bytes());
        });
        (format!("http://{addr}/dicom-web"), rx)
    }

    fn run(base: &str, target: &str) -> Vec<FindEvent> {
        let backend = DicomwebBackend::new(crate::config::DicomWebConfig::new(base));
        let req = RawFindRequest {
            qido_target: Some(target.to_owned()),
            ..RawFindRequest::new(
                crate::dicomhelper::qr_keys::InfoModel::StudyRoot,
                dicom_object::InMemDicomObject::new_empty(),
            )
        };
        let mut events = Vec::new();
        backend
            .raw_find_impl(&req, &QueryCancel::new(), &mut |e| events.push(e))
            .unwrap();
        events
    }

    #[test]
    fn a_query_goes_out_as_typed_and_its_answer_streams_back() {
        let (base, got) =
            one_shot_server("200 OK", r#"[{"0020000D":{"vr":"UI","Value":["1.2"]}}]"#);
        let events = run(&base, "studies?PatientName=Doe^J*&fuzzymatching=true");
        assert_eq!(
            got.recv().unwrap(),
            "GET /dicom-web/studies?PatientName=Doe^J*&fuzzymatching=true HTTP/1.1"
        );
        assert_eq!(identifiers(&events[..1]), ["1.2"]);
        match &events[1] {
            FindEvent::HttpDone {
                status, warnings, ..
            } => {
                assert_eq!(*status, 200);
                assert_eq!(warnings.len(), 1);
                assert!(warnings[0].contains("fuzzymatching"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_error_status_is_a_result_not_an_error() {
        let (base, _got) = one_shot_server("400 Bad Request", "Unknown attribute: Foo");
        let events = run(&base, "studies?Foo=1");
        assert!(matches!(
            &events[..],
            [FindEvent::HttpDone { status: 400, message, .. }] if message.contains("Foo")
        ));
    }
}
