// ---------------------------------------------------------------------------
// Query cancellation
// ---------------------------------------------------------------------------

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::backend::BackendError;

/// Cooperative cancellation handle for a top-level patient/study query.
///
/// Cancellation is **explicit only** — this handle carries no deadline. A query
/// that is merely slow (a filesystem scan over a network share can legitimately
/// run for minutes) is never killed behind the user's back. Instead the UI
/// checks back once the configured interval passes (see
/// `app::browser_tab::QueryCheckin`) and lets the user decide; only "Stop" sets
/// this flag.
///
/// Backends call [`QueryCancel::check`] at natural boundaries so a stopped query
/// unwinds promptly. Bounding a single blocking read is a *separate* concern and
/// is each backend's own per-connection setting (DIMSE `response_timeout_secs`,
/// the HTTP clients' request timeout) — deliberately not tied to this handle, so
/// that "keep waiting" cannot be undermined by a socket dying underneath it.
#[derive(Clone, Default)]
pub struct QueryCancel {
    flag: Arc<AtomicBool>,
}

impl QueryCancel {
    /// A fresh handle for a cancellable query.
    pub fn new() -> Self {
        Self::default()
    }

    /// A handle that is never cancelled (used by the non-cancellable query
    /// paths, which have no UI attached to stop them).
    pub fn none() -> Self {
        Self::default()
    }

    /// Signal cancellation from another thread (the UI, when the user stops a
    /// query or closes the tab).
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    /// `true` once cancelled explicitly.
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    /// Returns `Err` when the query has been stopped.
    pub fn check(&self) -> Result<(), BackendError> {
        if self.is_cancelled() {
            Err(BackendError("Query stopped".to_owned()))
        } else {
            Ok(())
        }
    }
}
