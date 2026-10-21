// ---------------------------------------------------------------------------
// Batched store (plan-10) — shard-level store types
// ---------------------------------------------------------------------------

use dicom_object::DefaultDicomObject;

use crate::backend::BackendError;
use crate::backend::send_rs::{SendRsResult, SendRsScope};

/// One instance queued for a batched store ([`DicomBackend::store_shard`]).
pub struct StoreItem {
    /// InstanceNumber, echoed back in [`StoreOutcome`] for progress display.
    pub number: String,
    /// The object to store, or the error message if fetching it failed
    /// (the store side reports it as a per-instance failure and moves on).
    pub object: Result<DefaultDicomObject, String>,
}

/// Per-instance result reported by [`DicomBackend::store_shard`].
#[derive(Debug)]
pub struct StoreOutcome {
    pub number: String,
    /// `None` = stored successfully.
    pub error: Option<String>,
}

/// Shard-level failure of [`DicomBackend::store_shard`].
pub enum StoreShardError {
    /// Transient failure to open the store channel (e.g. A-ASSOCIATE-RJ
    /// rejected-transient because the target is momentarily out of association
    /// slots). Guaranteed to be returned before any [`StoreOutcome`] was
    /// reported, so the caller may retry the whole shard after a backoff.
    Retryable(String),
    /// Hard failure; instances not yet reported through `on_result` were not
    /// stored and will not be by retrying.
    Fatal(BackendError),
}

/// Heuristic for retrying instance transfers on association-level errors
/// stringified by lower layers (e.g. the source PACS momentarily out of
/// association slots during a just-in-time retrieve).
pub fn is_retryable_transfer_error(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("association")
        || m.contains("connection refused")
        || m.contains("connection reset")
        || m.contains("timed out")
}

// ---------------------------------------------------------------------------
// Push-capable traits
// ---------------------------------------------------------------------------

/// Implemented by backends that can issue a SEND-RS transaction
/// (DICOMweb origin server pushes to a destination URL via STOW-RS).
pub trait SendRsCapable: Send + Sync {
    fn post_send_request(
        &self,
        scope: SendRsScope<'_>,
        tx_uid: &str,
        destination_url: &str,
        extra_params: &[(String, String)],
    ) -> Result<SendRsResult, BackendError>;

    fn get_send_result(
        &self,
        scope: SendRsScope<'_>,
        tx_uid: &str,
    ) -> Result<SendRsResult, BackendError>;
}

/// Progress snapshot delivered on each C-MOVE-RSP Pending.
pub struct CMovePushProgress {
    pub remaining: u16,
    pub completed: u16,
    pub failed: u16,
    pub warning: u16,
    /// Raw C-MOVE-RSP status word (0xFF00=Pending, 0x0000=Success, etc.).
    #[allow(dead_code)]
    pub status: u16,
}

/// Scope for a C-MOVE Push operation (external Move Destination).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CMovePushScope {
    pub study_uid: String,
    pub series_uid: Option<String>,
    pub sop_uid: Option<String>,
}

/// Implemented by backends that can issue a C-MOVE-RQ to an external AET
/// (source SCP delivers data to `destination_aet` directly; browser is orchestrator only).
pub trait CMovePushCapable: Send + Sync {
    fn cmove_push(
        &self,
        scope: &CMovePushScope,
        destination_aet: &str,
        on_progress: &mut dyn FnMut(CMovePushProgress),
    ) -> Result<(), BackendError>;

    /// Whether an IMAGE-level push (one SOP instance) is expected to work.
    /// `false` once the archive is known not to serve IMAGE-level C-MOVE: a
    /// push cannot fall back to SERIES level the way a retrieval does, since
    /// the external destination would receive the whole series (plan-67 D4).
    fn supports_instance_push(&self) -> bool {
        true
    }
}
