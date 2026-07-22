// ---------------------------------------------------------------------------
// Query cancellation
// ---------------------------------------------------------------------------

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backend::BackendError;

/// Cooperative cancellation handle for a top-level patient/study query.
///
/// Carries an optional deadline (the "Query Time-Out" setting) plus an explicit
/// cancel flag. Backends check [`QueryCancel::check`] at natural boundaries and
/// bound their blocking network reads to [`QueryCancel::remaining`] so a slow or
/// hung query is aborted rather than left running.
#[derive(Clone)]
pub struct QueryCancel {
    deadline: Option<Instant>,
    flag: Arc<AtomicBool>,
}

impl QueryCancel {
    /// A handle that times out `secs` from now. `0` means no timeout.
    pub fn with_timeout(secs: u64) -> Self {
        Self {
            deadline: (secs > 0).then(|| Instant::now() + Duration::from_secs(secs)),
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A handle that never times out and is never cancelled (used by the
    /// non-cancellable query paths).
    pub fn none() -> Self {
        Self {
            deadline: None,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Signal cancellation from another thread (e.g. the UI timeout watchdog).
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    /// `true` once cancelled explicitly or the deadline has elapsed.
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || self.deadline.is_some_and(|dl| Instant::now() >= dl)
    }

    /// The instant this query should be abandoned, if a timeout was set.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Time left until the deadline (`None` = no deadline). Saturates at zero.
    pub fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|dl| dl.saturating_duration_since(Instant::now()))
    }

    /// Returns `Err` when the query has been cancelled or timed out.
    pub fn check(&self) -> Result<(), BackendError> {
        if self.is_cancelled() {
            Err(BackendError("Query cancelled (timed out)".to_owned()))
        } else {
            Ok(())
        }
    }
}
