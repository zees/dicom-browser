//! A C-FIND sent exactly as built, answered response by response (plan-83
//! phase 2): the query editor's path to an archive.

use crate::dicomhelper::qr_keys::InfoModel;
use dicom_core::Tag;
use dicom_object::InMemDicomObject;
use std::time::Duration;

/// Priority (0000,0700) values (PS3.7 9.1.2.1).
pub const PRIORITY_MEDIUM: u16 = 0x0000;
pub const PRIORITY_HIGH: u16 = 0x0001;
pub const PRIORITY_LOW: u16 = 0x0002;

/// What to send. Nothing is added to `identifier`: no SpecificCharacterSet,
/// no QueryRetrieveLevel (plan-83 D3).
#[derive(Debug, Clone)]
pub struct RawFindRequest {
    /// Picks the Affected SOP Class and the presentation context.
    pub model: InfoModel,
    /// Send this SOP class instead of the model's, unknown ones included.
    pub sop_class_override: Option<String>,
    pub priority: u16,
    pub identifier: InMemDicomObject,
    /// DICOMweb: the QIDO-RS request to send, relative to the service's base
    /// URL (`studies?PatientName=…`), as the query editor built or the user
    /// typed it. `None`: translate `identifier` with default options. Other
    /// backends ignore it.
    pub qido_target: Option<String>,
}

impl RawFindRequest {
    pub fn new(model: InfoModel, identifier: InMemDicomObject) -> Self {
        Self {
            model,
            sop_class_override: None,
            priority: PRIORITY_MEDIUM,
            identifier,
            qido_target: None,
        }
    }

    /// The SOP class the request is sent under.
    pub fn sop_class(&self) -> &str {
        self.sop_class_override
            .as_deref()
            .unwrap_or_else(|| self.model.find_sop_class())
    }
}

/// One thing the archive did. `elapsed` counts from the start of the call.
///
/// A [`raw_find`](super::DicomBackend::raw_find) that returns `Ok` has sent
/// exactly one terminal event ([`Done`](Self::Done),
/// [`HttpDone`](Self::HttpDone), [`Rejected`](Self::Rejected) or
/// [`Aborted`](Self::Aborted)), last. A
/// refusal is a result the user asked to see, so it is an event, never `Err`.
#[derive(Debug, Clone)]
pub enum FindEvent {
    /// A pending response (`FF00`/`FF01`) and the identifier it carried. On
    /// DICOMweb, one object of the JSON answer, with the HTTP status.
    /// `identifier` is `None` when there was none, or it did not decode
    /// (`decode_error` says why).
    Response {
        status: u16,
        identifier: Option<InMemDicomObject>,
        decode_error: Option<String>,
        elapsed: Duration,
    },
    /// The final response: success, cancel (`FE00`), warning or failure,
    /// with the SCP's own explanation when it gave one.
    Done {
        status: u16,
        error_comment: String,
        offending: Vec<Tag>,
        /// A C-CANCEL-RQ had been sent: the SCP honoured it.
        after_cancel: bool,
        elapsed: Duration,
    },
    /// The QIDO-RS answer's HTTP status. An error status (400, 413, …) is a
    /// result too, with the server's explanation.
    HttpDone {
        status: u16,
        /// The request as sent: method and full URL.
        request: String,
        /// `Warning` header values (PS3.18 §8.3.4.4: ignored keys, truncated
        /// results).
        warnings: Vec<String>,
        /// Why the answer is not what was asked for: the start of an error
        /// response's body, or why a success body did not parse.
        message: String,
        elapsed: Duration,
    },
    /// No query took place: the association or the SOP class's presentation
    /// context was rejected.
    Rejected { reason: String, elapsed: Duration },
    /// The association ended without a final response: aborted by this
    /// side (a stop the SCP did not honour in time) or by the peer.
    Aborted {
        by_peer: bool,
        reason: String,
        elapsed: Duration,
    },
}

impl FindEvent {
    pub fn is_terminal(&self) -> bool {
        !matches!(self, FindEvent::Response { .. })
    }
}

/// An HTTP status with its reason phrase: `HTTP 400 Bad Request`.
pub fn http_status_text(status: u16) -> String {
    let reason = reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("");
    format!("HTTP {status} {reason}").trim_end().to_owned()
}

/// The error a backend without raw queries answers with.
pub const RAW_FIND_UNSUPPORTED: &str = "raw queries are not supported by this connection";
