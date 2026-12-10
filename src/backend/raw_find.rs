//! A C-FIND sent exactly as built, answered response by response (plan-83
//! phase 2): the query editor's path to an archive.

// Nothing outside the tests calls `raw_find` until the query tab does.
#![allow(
    dead_code,
    reason = "plan-83 phase 3: the query tab consumes these; remove then"
)]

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
}

impl RawFindRequest {
    pub fn new(model: InfoModel, identifier: InMemDicomObject) -> Self {
        Self {
            model,
            sop_class_override: None,
            priority: PRIORITY_MEDIUM,
            identifier,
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
/// [`Rejected`](Self::Rejected) or [`Aborted`](Self::Aborted)), last. A
/// refusal is a result the user asked to see, so it is an event, never `Err`.
#[derive(Debug, Clone)]
pub enum FindEvent {
    /// A pending response (`FF00`/`FF01`) and the identifier it carried.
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

/// The error a backend without raw queries answers with.
pub const RAW_FIND_UNSUPPORTED: &str = "raw queries are not supported by this connection";
