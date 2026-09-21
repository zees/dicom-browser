//! Per-archive snapshot of the tree's top two levels (plan-46).
//!
//! Opening a slow or large archive costs the full top-level query before
//! anything is usable. Plan-45 removed the blank screen — patients appear as
//! the query produces them — but not the *work*: every connect still asks the
//! archive for its entire study list. This store is what makes reopening an
//! archive paint the last known patient/study tree at once, clearly marked as
//! a cached view, while the update runs behind it.
//!
//! # The invariant that keeps it safe
//!
//! > **The cached tree is navigational only. No retrieval, open, send, delete
//! > or export is ever performed against cached node data.**
//!
//! Patients and studies are *labels you click through*. Series and instances
//! are *things you act on*: a stale series list produces a retrieve that fails,
//! or — worse — one that silently fetches an object that is no longer the
//! current one. So the snapshot stores exactly what the top-level query
//! returns and nothing deeper, and every restored study comes back with
//! `load_state = NotLoaded` and no series, so expanding it issues the same live
//! `query_series` it issues today. That boundary is structural: there is
//! nothing to remember to check (plan-46 §4.1).
//!
//! This is also why the filesystem backend is deliberately **not** in here.
//! `filesystem_cache.db` is an instance-level index of a source we own, and is
//! therefore authoritative; this is a study-level view of a source we do not
//! own, and is deliberately not (plan-46 §4.7).
//!
//! Patients are keyed by `patient_id` alone, matching the grouping every query
//! performs, so a restored snapshot cannot produce a grouping a fresh query
//! would not.
//!
//! Rows are scoped by [`archive_key`](crate::sqlite_cache::archive_key) and
//! every operation is best-effort: a broken cache degrades to today's
//! behaviour — query everything, keep nothing — and is logged, never surfaced
//! as an error.

mod maintenance;
mod read;
mod schema;
#[cfg(test)]
mod tests;
mod write;

use std::path::PathBuf;
use std::time::SystemTime;

use crate::backend::Patient;
use crate::backend::delta::ProbeState;
use crate::config::config_dir;

pub use maintenance::TreeCacheStats;

/// Generation of the snapshot format. Bump this whenever *what* is stored
/// about a patient or a study changes — a new column, a different attribute
/// encoding. A snapshot of another generation is ignored on read and swept by
/// [`ArchiveTreeCache::prune`].
///
/// `probe_state` is deliberately not covered: it is opaque JSON, so adding a
/// probe never forces every stored tree to be re-queried.
pub const SNAPSHOT_GEN: i64 = 1;

/// Default cap on the whole database, in bytes. Roughly 1 KB per study (mostly
/// the attributes JSON), so 50 000 studies — a very large PACS — is about
/// 50 MB.
pub const DEFAULT_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Hard age cut. A snapshot older than this is neither painted nor probed
/// against; it is dropped by [`ArchiveTreeCache::prune`] and re-queried cold.
///
/// Separate from the *max age between full sweeps* (plan-46 §4.6), which is
/// hours rather than days and only decides whether a probe may be trusted in
/// place of a sweep. This one bounds how long patient data lingers on disk at
/// all (plan-46 §8).
pub const DEFAULT_MAX_AGE_DAYS: u64 = 30;

/// What produced the tree being stored — and therefore whether `fetched_at`,
/// the *last full sweep* clock, moves.
///
/// The distinction is load-bearing: `fetched_at` is what the scheduled
/// re-grounding of plan-46 §4.6 is measured against, so an archive that keeps
/// answering a probe must not be able to postpone its next full sweep for ever
/// by being asked cheap questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotOrigin {
    /// A full top-level query. Moves `fetched_at` to now.
    Sweep,
    /// A targeted re-query the probe asked for. Updates the rows and keeps the
    /// clock where the last sweep left it.
    Delta,
}

/// A stored tree, as [`ArchiveTreeCache::load`] returns it.
#[derive(Debug, Clone)]
pub struct CachedTree {
    /// Studies carry `load_state = NotLoaded` and no series — see the module
    /// docs.
    pub patients: Vec<Patient>,
    /// When the last **full sweep** over this archive finished. A scoped
    /// update refreshes the rows without moving it.
    pub fetched_at: SystemTime,
    /// False when the query that produced it was stopped or failed partway. A
    /// partial snapshot is still worth painting, but a probe against one
    /// returns `Unknown` by construction: it cannot say "nothing else changed"
    /// about a list that was never complete (plan-46 §4.6).
    pub complete: bool,
    pub probe: ProbeState,
}

/// Handle to the archive tree cache. Cheap to clone; every operation opens its
/// own SQLite connection, matching the other two app-level caches.
#[derive(Debug, Clone)]
pub struct ArchiveTreeCache {
    db_path: PathBuf,
}

impl ArchiveTreeCache {
    /// The cache in the app config directory.
    pub fn open_default() -> Self {
        Self {
            db_path: config_dir().join("archive_tree.db"),
        }
    }

    /// A cache at an explicit path — used by tests.
    #[cfg(test)]
    pub fn at(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Where the cache lives on disk; shown in Settings.
    pub fn path(&self) -> &std::path::Path {
        &self.db_path
    }
}
