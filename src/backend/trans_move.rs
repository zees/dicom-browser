//! Trans-Move data model — the description of a transfer and the worker→dialog
//! progress messages.
//!
//! Shared between `ui::trans_move_dialog` (which builds a [`TransMoveRequest`]
//! and renders progress) and `app::trans_move_worker` (which performs the
//! transfer). The types live here, in `backend`, because both layers depend on
//! it and it is egui-free.

use std::path::PathBuf;
use std::sync::Arc;

use crate::backend::DicomBackend;

#[derive(Debug, Clone)]
pub enum TransMoveTransport {
    /// Browser retrieves from source and stores to target (existing behaviour).
    Direct,
    /// Source SCP pushes to an external DIMSE AE Title via C-MOVE.
    CMovePush { destination_aet: String },
    /// DICOMweb origin server pushes to a destination URL via STOW-RS.
    SendRsPush { destination_url: String },
}

// ---------------------------------------------------------------------------
// Worker → dialog channel types
// ---------------------------------------------------------------------------

// Fields are hand-aligned into columns for readability; keep rustfmt off this
// enum so the alignment survives.
#[rustfmt::skip]
pub enum TransMoveUpdate {
    SeriesStart {
        label: String,
        total: usize,
    },
    InstanceDone {
        number: String,
        done_in_series: usize,
        total_in_series: usize,
        is_error: bool,
        message: String,
    },
    Log {
        message: String,
        is_error: bool,
    },
    /// Emitted by both C-MOVE Push and SEND-RS Push on each poll/RSP.
    ServerPushProgress {
        label:     String,
        completed: u16,
        failed:    u16,
        warning:   u16,
        remaining: u16,
    },
    Done {
        total_done: usize,
        total_errors: usize,
    },
}

// ---------------------------------------------------------------------------
// Source scope (built by app from the tree selection)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct TransMoveInstance {
    pub sop_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
}

#[derive(Clone, Debug)]
pub struct TransMoveSeries {
    pub series_uid: String,
    pub series_label: String,
    /// Pre-loaded instances; empty = worker queries source backend.
    pub instances: Vec<TransMoveInstance>,
}

#[derive(Clone, Debug)]
pub struct TransMoveStudy {
    pub study_uid: String,
    /// Pre-loaded series; empty = worker queries source backend.
    pub series: Vec<TransMoveSeries>,
}

/// The complete description of what should be transferred.
#[derive(Clone, Debug)]
pub struct TransMoveSpec {
    pub studies: Vec<TransMoveStudy>,
    /// Human-readable summary shown in the dialog header.
    pub source_label: String,
}

#[derive(Clone, Debug)]
pub struct LocalTransMoveInstance {
    pub path: PathBuf,
    pub instance_number: String,
}

#[derive(Clone, Debug)]
pub struct LocalTransMoveSeries {
    pub series_label: String,
    pub instances: Vec<LocalTransMoveInstance>,
}

#[derive(Clone)]
pub enum TransMoveSource {
    Backend(Arc<dyn DicomBackend>),
    LocalFiles(Vec<LocalTransMoveSeries>),
}

impl TransMoveSource {
    pub fn action_label(&self) -> &'static str {
        match self {
            TransMoveSource::Backend(_) => "Send",
            TransMoveSource::LocalFiles(_) => "Send",
        }
    }

    pub fn supports_send_rs_push(&self) -> bool {
        match self {
            TransMoveSource::Backend(b) => b.as_send_rs_capable().is_some(),
            TransMoveSource::LocalFiles(_) => false,
        }
    }

    pub fn supports_cmove_push(&self) -> bool {
        match self {
            TransMoveSource::Backend(b) => b.as_cmove_push_capable().is_some(),
            TransMoveSource::LocalFiles(_) => false,
        }
    }

    pub fn supports_any_push(&self) -> bool {
        self.supports_send_rs_push() || self.supports_cmove_push()
    }
}

/// Returned by the dialog's `show()` when the user presses Send.
pub struct TransMoveRequest {
    pub spec: TransMoveSpec,
    pub source: TransMoveSource,
    /// Target address string (non-empty only for Direct mode).
    pub target_address: String,
    pub transport: TransMoveTransport,
}
